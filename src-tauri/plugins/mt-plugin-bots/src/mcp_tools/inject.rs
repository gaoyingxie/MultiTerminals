//! Zero-config-pollution per-session MCP injection builders for Claude, Codex, and Pi.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::discover::parse_codex_servers;
use super::{BotMcpTransport, ResolvedBotMcpServer, BOT_TOOLS_VERSION, PI_BOT_TOOLS_ENV};
use crate::store::save_json_atomic;

const WINDOWS_CMD_SHIMS: &[&str] = &[
    "npx", "npx.cmd", "npm", "npm.cmd", "pnpm", "pnpm.cmd", "pnpx", "pnpx.cmd", "yarn", "yarn.cmd",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexMcpConflict {
    pub server_name: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexMcpInjection {
    pub config: Map<String, Value>,
    pub injected_servers: Vec<String>,
    pub conflicts: Vec<CodexMcpConflict>,
}

fn string_map_to_json(map: &BTreeMap<String, String>) -> Value {
    Value::Object(map.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect())
}

fn str_vec_to_json(items: &[String]) -> Value {
    Value::Array(items.iter().map(|s| Value::String(s.clone())).collect())
}

pub fn is_windows_cmd_shim(command: &str) -> bool {
    let trimmed = command.trim().trim_matches('"');
    let file_name = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).to_ascii_lowercase();
    WINDOWS_CMD_SHIMS.contains(&file_name.as_str())
}

pub fn escape_cmd_shim_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len());
    for ch in arg.chars() {
        if matches!(ch, '&' | '|' | '<' | '>' | '^' | '(' | ')' | '%') {
            out.push_str("^^^");
        }
        out.push(ch);
    }
    out
}

pub fn build_claude_mcp_config(servers: &[ResolvedBotMcpServer], is_windows: bool) -> Value {
    let mut mcp_servers = Map::new();
    for server in servers {
        let mut entry = Map::new();
        match server.transport {
            BotMcpTransport::Http => {
                let Some(url) = server.url.as_deref() else { continue };
                entry.insert("type".into(), Value::String("http".into()));
                entry.insert("url".into(), Value::String(url.into()));
                if !server.headers.is_empty() {
                    entry.insert("headers".into(), string_map_to_json(&server.headers));
                }
            }
            BotMcpTransport::Stdio => {
                let Some(cmd) = server.command.as_deref() else { continue };
                entry.insert("type".into(), Value::String("stdio".into()));
                if is_windows && is_windows_cmd_shim(cmd) {
                    let mut wrapped = Vec::with_capacity(2 + server.args.len());
                    wrapped.push(Value::String("/c".into()));
                    wrapped.push(Value::String(escape_cmd_shim_arg(cmd)));
                    wrapped.extend(server.args.iter().map(|a| Value::String(escape_cmd_shim_arg(a))));
                    entry.insert("command".into(), Value::String("cmd".into()));
                    entry.insert("args".into(), Value::Array(wrapped));
                } else {
                    entry.insert("command".into(), Value::String(cmd.into()));
                    entry.insert("args".into(), str_vec_to_json(&server.args));
                }
                if !server.env.is_empty() {
                    entry.insert("env".into(), string_map_to_json(&server.env));
                }
            }
        }
        mcp_servers.insert(server.name.clone(), Value::Object(entry));
    }
    let mut root = Map::new();
    root.insert("mcpServers".into(), Value::Object(mcp_servers));
    Value::Object(root)
}

pub fn build_claude_mcp_config_for_current_os(servers: &[ResolvedBotMcpServer]) -> Value {
    build_claude_mcp_config(servers, cfg!(windows))
}

pub fn write_claude_runtime_mcp_file(
    data_dir: &Path,
    bot_id: &str,
    servers: &[ResolvedBotMcpServer],
) -> Result<Option<PathBuf>, String> {
    if servers.is_empty() {
        return Ok(None);
    }
    let safe_bot: String = bot_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let runtime_dir = data_dir.join("bots").join(".runtime");
    fs::create_dir_all(&runtime_dir)
        .map_err(|e| format!("failed to create bot MCP runtime dir {}: {e}", runtime_dir.display()))?;
    let path = runtime_dir.join(format!(
        "claude-mcp-{}-{}.json",
        if safe_bot.is_empty() { "bot" } else { &safe_bot },
        mt_host::mint_id("cfg"),
    ));
    save_json_atomic(&path, &build_claude_mcp_config_for_current_os(servers))?;
    Ok(Some(path))
}

pub fn default_codex_config_path() -> Option<PathBuf> {
    if let Ok(codex_home) = std::env::var("CODEX_HOME") {
        let trimmed = codex_home.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("config.toml"));
        }
    }
    let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).ok()?;
    let trimmed = home.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed).join(".codex").join("config.toml"))
}

pub fn load_codex_owner_stdio_servers(codex_config_path: &Path) -> BTreeSet<String> {
    fs::read_to_string(codex_config_path)
        .map(|content| parse_codex_owner_stdio_servers(&content))
        .unwrap_or_default()
}

pub fn parse_codex_owner_stdio_servers(toml_content: &str) -> BTreeSet<String> {
    parse_codex_servers(toml_content)
        .into_iter()
        .filter(|(_, parsed)| parsed.command.is_some())
        .map(|(name, _)| name)
        .collect()
}

pub fn build_codex_mcp_config(
    servers: &[ResolvedBotMcpServer],
    owner_stdio_servers: &BTreeSet<String>,
) -> CodexMcpInjection {
    let (mut config, mut injected_servers, mut conflicts) = (Map::new(), Vec::new(), Vec::new());
    for server in servers {
        match server.transport {
            BotMcpTransport::Http => {
                if owner_stdio_servers.contains(&server.name) {
                    conflicts.push(CodexMcpConflict {
                        server_name: server.name.clone(),
                        reason: format!(
                            "Skipped HTTP MCP server '{}': owner ~/.codex/config.toml already defines a stdio server with the same name",
                            server.name
                        ),
                    });
                    continue;
                }
                let Some(url) = server.url.as_deref() else { continue };
                config.insert(format!("mcp_servers.{}.url", server.name), Value::String(url.into()));
                if !server.headers.is_empty() {
                    config.insert(format!("mcp_servers.{}.http_headers", server.name), string_map_to_json(&server.headers));
                }
                injected_servers.push(server.name.clone());
            }
            BotMcpTransport::Stdio => {
                let Some(cmd) = server.command.as_deref() else { continue };
                config.insert(format!("mcp_servers.{}.command", server.name), Value::String(cmd.into()));
                if !server.args.is_empty() {
                    config.insert(format!("mcp_servers.{}.args", server.name), str_vec_to_json(&server.args));
                }
                if !server.env.is_empty() {
                    config.insert(format!("mcp_servers.{}.env", server.name), string_map_to_json(&server.env));
                }
                injected_servers.push(server.name.clone());
            }
        }
    }
    CodexMcpInjection { config, injected_servers, conflicts }
}

pub fn build_codex_mcp_overrides(servers: &[ResolvedBotMcpServer]) -> CodexMcpInjection {
    let owner_stdio = default_codex_config_path()
        .map(|p| load_codex_owner_stdio_servers(&p))
        .unwrap_or_default();
    build_codex_mcp_config(servers, &owner_stdio)
}

pub fn build_pi_mcp_env_payload(servers: &[ResolvedBotMcpServer]) -> Result<Option<String>, String> {
    if servers.is_empty() {
        return Ok(None);
    }
    let mut entries = Vec::with_capacity(servers.len());
    for server in servers {
        let mut obj = Map::new();
        obj.insert("name".into(), Value::String(server.name.clone()));
        match server.transport {
            BotMcpTransport::Http => {
                let Some(url) = server.url.as_deref() else { continue };
                obj.insert("transport".into(), Value::String("http".into()));
                obj.insert("url".into(), Value::String(url.into()));
                if !server.headers.is_empty() {
                    obj.insert("headers".into(), string_map_to_json(&server.headers));
                }
            }
            BotMcpTransport::Stdio => {
                let Some(cmd) = server.command.as_deref() else { continue };
                obj.insert("transport".into(), Value::String("stdio".into()));
                obj.insert("command".into(), Value::String(cmd.into()));
                if !server.args.is_empty() {
                    obj.insert("args".into(), str_vec_to_json(&server.args));
                }
                if !server.env.is_empty() {
                    obj.insert("env".into(), string_map_to_json(&server.env));
                }
            }
        }
        entries.push(Value::Object(obj));
    }
    if entries.is_empty() {
        return Ok(None);
    }
    let payload = serde_json::json!({ "version": BOT_TOOLS_VERSION, "servers": entries });
    serde_json::to_string(&payload)
        .map(Some)
        .map_err(|e| format!("failed to serialize {PI_BOT_TOOLS_ENV} payload: {e}"))
}
