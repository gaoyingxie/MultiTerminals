//! Launch specification validation, reserved flag guards and CLI argument construction.

use crate::agent_policy::{
    CHAT_PERMISSIONS, CLAUDE_EFFORT_LEVELS, CODEX_EFFORT_LEVELS, PI_EFFORT_LEVELS,
};

use super::wire::CODEX_APP_SERVER;
use super::ChatProcessSpec;

/// Flags this module refuses to compose, borrowed from Orca's `rpc-launch.ts`. `--mode` is repeated by construction (we pass `rpc`); `--print` would exit after the first prompt; `--resume`/`--continue` prompt in the TUI and never return; `--fork`/`--session-dir` would silently bind a different session than the tab is showing.
pub(super) const RESERVED: &[&str] = &[
    "--mode",
    "--print",
    "-p",
    "--resume",
    "-r",
    "--continue",
    "-c",
    "--no-session",
    "--fork",
    "--session",
    "--session-id",
    "--session-dir",
    "--model",
    "--provider",
    "--",
    // Claude's framing and permission flags are composed here too; an extra `--output-format text` would break the reader, and a second `--resume` would name a different conversation than the tab.
    "--input-format",
    "--output-format",
    "--include-partial-messages",
    "--allow-dangerously-skip-permissions",
    "--dangerously-skip-permissions",
    "--permission-mode",
    "--permission-prompts",
    "--permission-prompt-tool",
    "--verbose",
];

/// Flags Codex's `app-server` must not be handed: the transport is this module's (`--listen stdio://`), and a websocket listener would leave the reader with nothing to read. `RESERVED` does not apply — its `-c` is pi's `--continue`, while Codex's `-c key=value` is the one passthrough a Codex user actually needs.
pub(super) const CODEX_RESERVED: &[&str] = &[
    "--listen",
    "--stdio",
    "--ws-auth",
    "--ws-token-file",
    "--ws-token-sha256",
    "--ws-shared-secret-file",
    "--ws-issuer",
    "--ws-audience",
    "--ws-max-clock-skew-seconds",
    "--",
    // Prints and exits: the tab would show a process that ended for no reason.
    "-h",
    "--help",
];

/// Canonical agent runtime kind shared via `mt-host`.
pub(crate) type Agent = mt_host::agent_kind::AgentKind;

pub(super) fn parse_agent(spec: &ChatProcessSpec) -> Result<Agent, String> {
    match spec.agent.as_deref() {
        None | Some("pi") => Ok(Agent::Pi),
        Some("claude") => Ok(Agent::Claude),
        Some("codex") => Ok(Agent::Codex),
        Some(other) => Err(format!("Unknown agent: {other}")),
    }
}

pub(super) fn claude_permission(spec: &ChatProcessSpec) -> &str {
    spec.permission.as_deref().unwrap_or("acceptEdits")
}

/// Reject a value that cannot be one argv entry, plus the one character `cmd.exe` would re-interpret on Windows.
pub(super) fn validate_value(label: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{label} cannot be empty"));
    }
    if value.chars().any(|c| c.is_control() || c == '"') {
        return Err(format!("{label} contains invalid characters"));
    }
    Ok(())
}

pub(super) fn validate_claude_effort(level: &str) -> Result<(), String> {
    let level = level.trim();
    validate_value("effort level", level)?;
    if !CLAUDE_EFFORT_LEVELS.contains(&level) {
        return Err(format!("Unsupported Claude effort level: {level}"));
    }
    Ok(())
}

pub(super) fn validate_pi_thinking(level: &str) -> Result<(), String> {
    let level = level.trim();
    validate_value("thinking level", level)?;
    if !PI_EFFORT_LEVELS.contains(&level) {
        return Err(format!("Unsupported Pi thinking level: {level}"));
    }
    Ok(())
}

pub(super) fn validate_codex_effort(level: &str) -> Result<(), String> {
    let level = level.trim();
    validate_value("effort level", level)?;
    if !CODEX_EFFORT_LEVELS.contains(&level) {
        return Err(format!("Unsupported Codex effort level: {level}"));
    }
    Ok(())
}


/// The whole of "may this be launched".
pub fn validate(spec: &ChatProcessSpec) -> Result<(), String> {
    validate_value("tabId", &spec.tab_id)?;
    validate_value("cwd", &spec.cwd)?;
    let agent = parse_agent(spec)?;

    match agent {
        Agent::Pi => {
            if spec.permission.is_some() {
                return Err("permission is only for Claude".into());
            }
            if let Some(fork) = &spec.fork_from {
                // `--fork` starts a new session file; `--session` opens one.
                if spec.session_file.is_some() {
                    return Err("forkFrom cannot be combined with sessionFile".into());
                }
                validate_value("forkFrom", fork)?;
            }
            match (&spec.session_file, &spec.session_id) {
                (Some(_), Some(_)) => {
                    return Err("pass only one of sessionFile and sessionId: one resumes, the other lists".into())
                }
                (None, None) => {
                    return Err("sessionFile or sessionId is required to bind the session".into())
                }
                (Some(file), None) => validate_value("sessionFile", file)?,
                (None, Some(id)) => validate_value("sessionId", id)?,
            }
            if spec.provider.is_some() && spec.model.is_none() {
                return Err("provider must be given together with model".into());
            }
            if let Some(model) = &spec.model {
                validate_value("model", model)?;
            }
            if let Some(provider) = &spec.provider {
                validate_value("provider", provider)?;
            }
        }
        Agent::Claude => {
            if spec.session_file.is_some() {
                return Err("Claude resumes with sessionId; sessionFile is not accepted".into());
            }
            if spec.fork_from.is_some() {
                return Err("forkFrom is pi-only; Claude forks by cutting its transcript".into());
            }
            if spec.provider.is_some() {
                return Err("a Claude model is just a name; provider is not accepted".into());
            }
            if let Some(id) = &spec.session_id {
                validate_value("sessionId", id)?;
                if !crate::agent_session::is_agent_session_id(id) {
                    return Err(format!("Claude sessionId must be a UUID: {id}"));
                }
            }
            if let Some(model) = &spec.model {
                validate_value("model", model)?;
            }
            let permission = claude_permission(spec);
            if !CHAT_PERMISSIONS.contains(&permission) {
                return Err(format!("Unsupported Claude permission mode: {permission}"));
            }
        }
        Agent::Codex => {
            if spec.session_file.is_some() {
                return Err("Codex resumes a thread by its id (sessionId); sessionFile is not accepted".into());
            }
            if spec.fork_from.is_some() {
                return Err("forkFrom is pi-only; Codex forks over its protocol (thread/fork)".into());
            }
            if spec.provider.is_some() {
                return Err("a Codex model is just a name; provider is not accepted".into());
            }
            if let Some(id) = &spec.session_id {
                validate_value("sessionId", id)?;
            }
            if let Some(model) = &spec.model {
                validate_value("model", model)?;
            }
            // The same modes Claude takes: the chat surface offers one picker for both, and `codex_policy` translates each of them.
            if let Some(permission) = spec.permission.as_deref() {
                if !CHAT_PERMISSIONS.contains(&permission) {
                    return Err(format!("Unsupported permission mode: {permission}"));
                }
            }
        }
    }

    let reserved = if agent == Agent::Codex { CODEX_RESERVED } else { RESERVED };
    let mut seen_effort = false;
    let mut seen_thinking = false;
    let mut i = 0;
    while i < spec.extra_args.len() {
        let arg = &spec.extra_args[i];
        if !arg.starts_with('-') {
            return Err(format!("Extra arguments must be options: {arg} (prompts go through RPC, not the command line)"));
        }
        let flag = arg.split('=').next().unwrap_or(arg);
        if reserved.contains(&flag) {
            return Err(format!("Unsupported passthrough argument: {flag}"));
        }
        validate_value("extra argument", arg)?;
        match agent {
            Agent::Pi => {
                if arg.starts_with("--effort") {
                    return Err("--effort is only supported for Claude".into());
                }
                if arg == "--thinking" {
                    // Pi CLI requires `--thinking <level>` as two separate argv tokens; `--thinking=<level>` fails with `Unknown option: --thinking`.
                    if seen_thinking {
                        return Err("Duplicate --thinking argument".into());
                    }
                    seen_thinking = true;
                    let Some(level) = spec.extra_args.get(i + 1) else {
                        return Err("Extra argument --thinking requires a level value".into());
                    };
                    if level.starts_with('-') {
                        return Err(format!("Invalid --thinking level: {level}"));
                    }
                    validate_pi_thinking(level)?;
                    i += 2;
                    continue;
                }
                if arg.starts_with("--thinking") {
                    return Err(format!(
                        "Pi --thinking must be passed as two tokens: --thinking <level> (got {arg})"
                    ));
                }
            }
            Agent::Claude => {
                if arg.starts_with("--thinking") {
                    return Err("--thinking is not supported for Claude".into());
                }
                if arg == "--effort" {
                    // Older app data stored Claude's effort as two tokens (`--effort max`). Accept it as an option+value pair while still rejecting missing, unknown or duplicate levels.
                    if seen_effort {
                        return Err("Duplicate --effort argument".into());
                    }
                    seen_effort = true;
                    let Some(level) = spec.extra_args.get(i + 1) else {
                        return Err("Extra argument --effort requires a level value".into());
                    };
                    if level.starts_with('-') {
                        return Err(format!("Invalid --effort level: {level}"));
                    }
                    validate_claude_effort(level)?;
                    i += 2;
                    continue;
                }
                if let Some(level) = arg.strip_prefix("--effort=") {
                    if seen_effort {
                        return Err("Duplicate --effort argument".into());
                    }
                    seen_effort = true;
                    validate_claude_effort(level)?;
                    i += 1;
                    continue;
                }
                if arg.starts_with("--effort") {
                    return Err(format!("Unsupported --effort argument: {arg}"));
                }
            }
            Agent::Codex => {
                if arg.starts_with("--effort") {
                    return Err("--effort is not supported for Codex; use --config=model_reasoning_effort=<level>".into());
                }
                if arg.starts_with("--thinking") {
                    return Err("--thinking is not supported for Codex".into());
                }
                if let Some(level) = arg.strip_prefix("--config=model_reasoning_effort=") {
                    validate_codex_effort(level)?;
                }
            }
        }
        i += 1;
    }
    Ok(())
}

/// The argv this module hands to the agent. Claude's line is fixed except for resume/model/permission: `-p` is not "print once" here, it is the non-interactive entry point whose input format happens to be the same JSONL stream this app already speaks. `--verbose` is required by the CLI alongside `--output-format stream-json`. Codex's line is the app-server on stdio and nothing more: the thread, its model and its permissions all go over the wire, per thread.
pub fn build_args(spec: &ChatProcessSpec) -> Vec<String> {
    let agent = parse_agent(spec).unwrap_or(Agent::Pi);
    let mut args: Vec<String> = match agent {
        Agent::Pi => vec!["--mode".to_string(), "rpc".to_string()],
        Agent::Claude => vec![
            "-p".into(),
            "--input-format".into(),
            "stream-json".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "--include-partial-messages".into(),
            // `set_permission_mode` answers `bypass_not_launched` unless the process was launched with one of these. This one only permits the mode; `--permission-mode` still decides what starts.
            "--allow-dangerously-skip-permissions".into(),
            "--permission-mode".into(),
            claude_permission(spec).into(),
            // `host` opts into asking this process; `stdio` names the channel.
            "--permission-prompts".into(),
            "host".into(),
            "--permission-prompt-tool=stdio".into(),
        ],
        Agent::Codex => CODEX_APP_SERVER.map(String::from).to_vec(),
    };

    match agent {
        Agent::Pi => {
            if let Some(fork) = &spec.fork_from {
                args.push("--fork".into());
                args.push(fork.clone());
            }
            if let Some(file) = &spec.session_file {
                args.push("--session".into());
                args.push(file.clone());
            } else if let Some(id) = &spec.session_id {
                args.push("--session-id".into());
                args.push(id.clone());
            }
            if let Some(provider) = &spec.provider {
                args.push("--provider".into());
                args.push(provider.clone());
            }
        }
        Agent::Claude => {
            if let Some(id) = &spec.session_id {
                args.push(if spec.fresh == Some(true) { "--session-id" } else { "--resume" }.into());
                args.push(id.clone());
            }
        }
        Agent::Codex => {}
    }

    // Codex does not take `--model` on the command line.
    if let Some(model) = spec.model.as_ref().filter(|_| agent != Agent::Codex) {
        args.push("--model".into());
        args.push(model.clone());
    }
    args.extend(spec.extra_args.iter().cloned());
    args
}

/// Claude's permission modes translated into Codex's approval policy and sandbox names.
/// Matches `codexPermissionConfig`; `dontAsk` shares `auto`'s sandbox.
pub(super) fn codex_policy(permission: Option<&str>) -> (&'static str, &'static str) {
    match permission {
        Some("bypassPermissions") => ("never", "danger-full-access"),
        Some("auto") | Some("dontAsk") => ("never", "workspace-write"),
        Some("manual") => ("untrusted", "workspace-write"),
        Some("plan") => ("on-request", "read-only"),
        _ => ("on-request", "workspace-write"),
    }
}

