//! Per-bot MCP server configuration (`<bot_home>/tools.json`), safe redacting summaries,
//! zero-config-pollution builders for Claude / Codex / Pi, and connectivity probes.

mod discover;
mod inject;
mod probe;

#[cfg(test)]
mod mcp_tools_tests;

pub use discover::{
    discover_local_mcp_servers, discover_local_mcp_servers_from_home, LocalMcpServerCandidate,
};
pub use inject::{
    build_claude_mcp_config, build_claude_mcp_config_for_current_os, build_codex_mcp_config,
    build_codex_mcp_overrides, build_pi_mcp_env_payload, default_codex_config_path,
    escape_cmd_shim_arg, is_windows_cmd_shim, load_codex_owner_stdio_servers,
    parse_codex_owner_stdio_servers, write_claude_runtime_mcp_file, CodexMcpConflict,
    CodexMcpInjection,
};
pub use probe::{
    test_mcp_server_connectivity, test_mcp_server_connectivity_with, McpConnectivityResult,
};

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::secrets_dpapi::{list_secret_keys, read_secret_map, validate_secret_id};
use super::store::{
    encode_collection_slice, load_resilient_object, save_resilient_object, take_resilient_array,
};

pub const BOT_TOOLS_FILE: &str = "tools.json";
pub const BOT_TOOLS_VERSION: u32 = 1;
pub const PI_BOT_TOOLS_ENV: &str = "MT_PI_BOT_TOOLS";

const MAX_SERVER_NAME_LEN: usize = 64;

fn default_tools_version() -> u32 { BOT_TOOLS_VERSION }
fn default_true() -> bool { true }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotMcpTransport {
    Http,
    Stdio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotMcpServerConfig {
    pub name: String,
    pub transport: BotMcpTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_credential_id: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_names: Vec<String>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotToolsFile {
    #[serde(default = "default_tools_version")]
    pub version: u32,
    #[serde(default)]
    pub servers: Vec<BotMcpServerConfig>,
    #[serde(skip)]
    pub preserved_servers: Vec<serde_json::Value>,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for BotToolsFile {
    fn default() -> Self {
        Self {
            version: BOT_TOOLS_VERSION,
            servers: Vec::new(),
            preserved_servers: Vec::new(),
            extra: serde_json::Map::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotMcpServerSummary {
    pub name: String,
    pub transport: BotMcpTransport,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_credential_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_names: Vec<String>,
    pub has_credentials: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedBotMcpServer {
    pub name: String,
    pub transport: BotMcpTransport,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl fmt::Debug for ResolvedBotMcpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let header_keys: Vec<&String> = self.headers.keys().collect();
        let env_keys: Vec<&String> = self.env.keys().collect();
        f.debug_struct("ResolvedBotMcpServer")
            .field("name", &self.name)
            .field("transport", &self.transport)
            .field("url", &self.url)
            .field("header_keys", &header_keys)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env_keys", &env_keys)
            .finish()
    }
}

pub fn validate_mcp_server_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("MCP server name must not be empty".into());
    }
    if name.len() > MAX_SERVER_NAME_LEN {
        return Err(format!("MCP server name '{name}' exceeds maximum length of {MAX_SERVER_NAME_LEN} characters"));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(format!("invalid MCP server name '{name}': must start with an ASCII letter or digit"));
    }
    if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_') {
        return Err(format!("invalid MCP server name '{name}': only ASCII letters, digits, '-', and '_' are allowed"));
    }
    Ok(())
}

pub fn validate_http_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err("HTTP MCP server url must not be empty".into());
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("HTTP MCP server url must not contain whitespace or control characters".into());
    }
    let rest = strip_ascii_prefix_ignore_case(url, "https://")
        .or_else(|| strip_ascii_prefix_ignore_case(url, "http://"))
        .ok_or_else(|| "HTTP MCP server url must start with http:// or https://".to_string())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(authority);
    if host_port.is_empty() {
        return Err("HTTP MCP server url is missing host".into());
    }
    if let Some(bracketed) = host_port.strip_prefix('[') {
        let (ipv6_host, after) = bracketed.split_once(']')
            .ok_or_else(|| "HTTP MCP server url has unclosed IPv6 host bracket".to_string())?;
        if ipv6_host.is_empty() {
            return Err("HTTP MCP server url has empty IPv6 host".into());
        }
        if !after.is_empty() {
            let port_str = after.strip_prefix(':')
                .ok_or_else(|| "HTTP MCP server url has invalid characters after IPv6 host".to_string())?;
            parse_port(port_str)?;
        }
    } else if let Some((host, port_str)) = host_port.rsplit_once(':') {
        if host.is_empty() {
            return Err("HTTP MCP server url is missing host".into());
        }
        parse_port(port_str)?;
    }
    Ok(())
}

fn parse_port(port_str: &str) -> Result<u16, String> {
    let port: u16 = port_str.parse().map_err(|_| format!("HTTP MCP server url has invalid port '{port_str}'"))?;
    if port == 0 {
        return Err("HTTP MCP server url port must be between 1 and 65535".into());
    }
    Ok(port)
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let (head, tail) = s.split_at_checked(prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(tail)
}

pub fn validate_mcp_server_config(server: &BotMcpServerConfig) -> Result<(), String> {
    validate_mcp_server_name(&server.name)?;
    for h in &server.header_names {
        if h.trim().is_empty() || h.contains([':', '\r', '\n', '\0']) || h.chars().any(char::is_control) {
            return Err(format!("MCP server '{}' has invalid header name '{h}'", server.name));
        }
    }
    for e in &server.env_names {
        if e.trim().is_empty() || e.contains(['=', '\r', '\n', '\0']) || e.chars().any(char::is_control) {
            return Err(format!("MCP server '{}' has invalid env variable name '{e}'", server.name));
        }
    }
    if let Some(cid) = server.credential_id.as_deref() { validate_secret_id(cid, "credential_id")?; }
    if let Some(cid) = server.env_credential_id.as_deref() { validate_secret_id(cid, "env_credential_id")?; }
    match server.transport {
        BotMcpTransport::Http => {
            let url = server.url.as_deref()
                .ok_or_else(|| format!("HTTP MCP server '{}' requires a url", server.name))?;
            validate_http_url(url)?;
        }
        BotMcpTransport::Stdio => {
            let cmd = server.command.as_deref().map(str::trim).filter(|s| !s.is_empty())
                .ok_or_else(|| format!("stdio MCP server '{}' requires a command", server.name))?;
            if cmd.contains(['\0', '\r', '\n']) {
                return Err(format!("stdio MCP server '{}' command contains invalid control characters", server.name));
            }
            if server.args.iter().any(|a| a.contains(['\0', '\r', '\n'])) {
                return Err(format!("stdio MCP server '{}' arg contains invalid control characters", server.name));
            }
        }
    }
    Ok(())
}

pub fn validate_tools_file(file: &BotToolsFile) -> Result<(), String> {
    let mut seen_lower = HashSet::with_capacity(file.servers.len());
    for server in &file.servers {
        validate_mcp_server_config(server)?;
        if !seen_lower.insert(server.name.to_ascii_lowercase()) {
            return Err(format!("duplicate MCP server name '{}' (names are matched case-insensitively)", server.name));
        }
    }
    Ok(())
}

pub fn tools_file_path(bot_home: &Path) -> PathBuf { bot_home.join(BOT_TOOLS_FILE) }

pub fn load_bot_tools(bot_home: &Path) -> BotToolsFile {
    let Some(mut obj) = load_resilient_object(&tools_file_path(bot_home), BOT_TOOLS_FILE, BOT_TOOLS_VERSION, None) else {
        return BotToolsFile::default();
    };
    let decoded = take_resilient_array::<BotMcpServerConfig>(&mut obj.map, "servers", BOT_TOOLS_FILE);
    BotToolsFile {
        version: obj.version,
        servers: decoded.items,
        preserved_servers: decoded.preserved_raw,
        extra: obj.map,
    }
}

pub fn save_bot_tools(bot_home: &Path, file: &BotToolsFile) -> Result<(), String> {
    validate_tools_file(file)?;
    let servers = encode_collection_slice(&file.servers, &file.preserved_servers)?;
    save_resilient_object(
        &tools_file_path(bot_home),
        file.version.max(BOT_TOOLS_VERSION),
        &file.extra,
        &[("servers", servers)],
    )
}

fn sanitize_url_for_summary(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else { return url.to_string() };
    let after_scheme = &url[scheme_end + 3..];
    let authority_end = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    let Some((_, host_port)) = after_scheme[..authority_end].rsplit_once('@') else {
        return url.to_string();
    };
    format!("{}***@{}{}", &url[..scheme_end + 3], host_port, &after_scheme[authority_end..])
}

pub fn summarize_server(
    server: &BotMcpServerConfig,
    stored_header_keys: &[String],
    stored_env_keys: &[String],
) -> BotMcpServerSummary {
    let header_names: Vec<String> = server.header_names.iter().chain(stored_header_keys)
        .cloned().collect::<BTreeSet<_>>().into_iter().collect();
    let env_names: Vec<String> = server.env_names.iter().chain(stored_env_keys)
        .cloned().collect::<BTreeSet<_>>().into_iter().collect();
    let has_credentials = server.credential_id.is_some() || server.env_credential_id.is_some()
        || !header_names.is_empty() || !env_names.is_empty();
    BotMcpServerSummary {
        name: server.name.clone(),
        transport: server.transport,
        enabled: server.enabled,
        url: server.url.as_deref().map(sanitize_url_for_summary),
        command: server.command.clone(),
        args: server.args.clone(),
        credential_id: server.credential_id.clone(),
        env_credential_id: server.env_credential_id.clone(),
        header_names,
        env_names,
        has_credentials,
    }
}

pub fn summarize_bot_tools(data_dir: &Path, bot_id: &str, bot_home: &Path) -> Result<Vec<BotMcpServerSummary>, String> {
    let file = load_bot_tools(bot_home);
    Ok(file.servers.iter().map(|s| {
        let h = s.credential_id.as_deref().and_then(|c| list_secret_keys(data_dir, bot_id, c).ok()).unwrap_or_default();
        let e = s.env_credential_id.as_deref().and_then(|c| list_secret_keys(data_dir, bot_id, c).ok()).unwrap_or_default();
        summarize_server(s, &h, &e)
    }).collect())
}

fn decrypt_optional_secret(
    data_dir: &Path,
    bot_id: &str,
    server_name: &str,
    cred_id: Option<&str>,
    label: &str,
    warnings: &mut Vec<String>,
) -> Option<BTreeMap<String, String>> {
    let Some(cid) = cred_id else { return Some(BTreeMap::new()) };
    match read_secret_map(data_dir, bot_id, cid) {
        Ok(Some(map)) => Some(map),
        Ok(None) => {
            warnings.push(format!("MCP server '{server_name}' references missing {label} '{cid}'"));
            Some(BTreeMap::new())
        }
        Err(err) => {
            warnings.push(format!("skipped MCP server '{server_name}': failed to decrypt {label} '{cid}': {err}"));
            None
        }
    }
}

pub fn resolve_enabled_servers(data_dir: &Path, bot_id: &str, bot_home: &Path) -> (Vec<ResolvedBotMcpServer>, Vec<String>) {
    let file = load_bot_tools(bot_home);
    let (mut resolved, mut warnings) = (Vec::new(), Vec::new());
    for server in &file.servers {
        if !server.enabled { continue; }
        if let Err(err) = validate_mcp_server_config(server) {
            warnings.push(format!("skipped invalid MCP server '{}': {err}", server.name));
            continue;
        }
        let Some(headers) = decrypt_optional_secret(data_dir, bot_id, &server.name, server.credential_id.as_deref(), "credential", &mut warnings) else {
            continue;
        };
        let Some(env) = decrypt_optional_secret(data_dir, bot_id, &server.name, server.env_credential_id.as_deref(), "env credential", &mut warnings) else {
            continue;
        };
        resolved.push(ResolvedBotMcpServer {
            name: server.name.clone(),
            transport: server.transport,
            url: server.url.clone(),
            headers,
            command: server.command.clone(),
            args: server.args.clone(),
            env,
        });
    }
    (resolved, warnings)
}
