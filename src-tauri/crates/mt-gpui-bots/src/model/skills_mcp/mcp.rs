//! MCP command-line argv quoting, server presets, JSON import & redaction,
//! secret masking, form validation, and conflict detection.

use std::collections::{BTreeMap, HashSet};

use mt_plugin_bots::mcp_tools::{self, BotMcpServerSummary, BotMcpTransport};
use mt_plugin_bots::types::BotMcpServerUpsertInput;
use serde_json::Value;

// ------------------------------------------------------- MCP command args

fn is_arg_ws(ch: char) -> bool { matches!(ch, ' ' | '\t' | '\n' | '\r') }

/// Parse a CLI argument string into argv, preserving Windows path backslashes
/// and handling single/double quotes and escaped quotes.
pub fn parse_command_args(raw: &str) -> Vec<String> {
    let chars: Vec<char> = raw.chars().collect();
    let (mut args, mut cur, mut has_tok, mut quote, mut i) = (Vec::new(), String::new(), false, None, 0);
    while i < chars.len() {
        let ch = chars[i];
        if quote.is_none() && is_arg_ws(ch) {
            if has_tok { args.push(std::mem::take(&mut cur)); has_tok = false; }
            i += 1;
            continue;
        }
        if ch == '\\' {
            let mut n = 0;
            while i + n < chars.len() && chars[i + n] == '\\' { n += 1; }
            let after = chars.get(i + n).copied();
            let target = quote.or(after.filter(|c| *c == '"' || *c == '\''));
            if let (Some(tq), Some(ach)) = (target, after) {
                if ach == tq {
                    for _ in 0..n / 2 { cur.push('\\'); }
                    has_tok = true;
                    if n % 2 == 1 { cur.push(ach); i += n + 1; } else { i += n; }
                    continue;
                }
            }
            for _ in 0..n { cur.push('\\'); }
            has_tok = true;
            i += n;
            continue;
        }
        if let Some(q) = quote {
            if ch == q { quote = None; } else { cur.push(ch); }
            has_tok = true;
            i += 1;
            continue;
        }
        if ch == '"' || ch == '\'' { quote = Some(ch); has_tok = true; i += 1; continue; }
        cur.push(ch);
        has_tok = true;
        i += 1;
    }
    if has_tok { args.push(cur); }
    args
}

pub fn format_command_args(args: &[String]) -> String {
    args.iter().map(|arg| {
        if !arg.is_empty() && !arg.chars().any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"' | '\'')) {
            return arg.clone();
        }
        let (mut out, mut bs) = (String::from("\""), 0usize);
        for ch in arg.chars() {
            if ch == '\\' { bs += 1; }
            else if ch == '"' {
                for _ in 0..bs * 2 + 1 { out.push('\\'); }
                out.push('"');
                bs = 0;
            } else {
                for _ in 0..bs { out.push('\\'); }
                bs = 0;
                out.push(ch);
            }
        }
        for _ in 0..bs * 2 { out.push('\\'); }
        out.push('"');
        out
    }).collect::<Vec<_>>().join(" ")
}

// ----------------------------------------------------------- MCP presets

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpServerPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub transport: BotMcpTransport,
    pub url: Option<&'static str>,
    pub command: Option<&'static str>,
    pub args: &'static [&'static str],
    pub suggested_secret_keys: &'static [&'static str],
    pub note: &'static str,
}

const fn stdio_preset(
    id: &'static str, label: &'static str, category: &'static str, description: &'static str,
    command: &'static str, args: &'static [&'static str], secrets: &'static [&'static str], note: &'static str,
) -> McpServerPreset {
    McpServerPreset {
        id, name: id, label, category, description, transport: BotMcpTransport::Stdio,
        url: None, command: Some(command), args, suggested_secret_keys: secrets, note,
    }
}

const fn http_preset(
    id: &'static str, label: &'static str, category: &'static str, description: &'static str,
    url: &'static str, secrets: &'static [&'static str], note: &'static str,
) -> McpServerPreset {
    McpServerPreset {
        id, name: id, label, category, description, transport: BotMcpTransport::Http,
        url: Some(url), command: None, args: &[], suggested_secret_keys: secrets, note,
    }
}

pub const MCP_SERVER_PRESETS: [McpServerPreset; 9] = [
    stdio_preset("github", "GitHub", "code",
        "Inspect repositories, issues, and pull requests through the GitHub MCP server.",
        "npx", &["-y", "@modelcontextprotocol/server-github"], &["GITHUB_PERSONAL_ACCESS_TOKEN"],
        "Provide GITHUB_PERSONAL_ACCESS_TOKEN in environment secrets."),
    http_preset("linear", "Linear", "team", "Search and update Linear issues and projects.",
        "https://mcp.linear.app/mcp", &["Authorization"], "Provide an Authorization header secret."),
    http_preset("notion", "Notion", "docs", "Search and read shared Notion pages and databases.",
        "https://mcp.notion.com/mcp", &["Authorization"], "Provide a Notion integration token header."),
    http_preset("context7", "Context7", "docs", "Fetch up-to-date library documentation and examples.",
        "https://mcp.context7.com/mcp", &[], "Works without credentials for public docs."),
    stdio_preset("playwright", "Playwright", "browser",
        "Drive a local browser for page inspection and UI checks.",
        "npx", &["-y", "@playwright/mcp@latest"], &[], "Runs locally with no credentials."),
    stdio_preset("filesystem", "Filesystem", "code",
        "Read and write files under an allowlisted directory.",
        "npx", &["-y", "@modelcontextprotocol/server-filesystem"], &[],
        "Pass the allowed directory as an extra argument."),
    stdio_preset("fetch", "Fetch", "data", "Fetch and convert web pages for summarization.",
        "uvx", &["mcp-server-fetch"], &[], "Runs locally with no credentials."),
    stdio_preset("postgres", "Postgres", "data", "Query a PostgreSQL database with read/write tools.",
        "npx", &["-y", "@modelcontextprotocol/server-postgres"], &["POSTGRES_CONNECTION_STRING"],
        "Provide POSTGRES_CONNECTION_STRING in environment secrets."),
    stdio_preset("slack", "Slack", "team",
        "List channels, read threads, and post workspace updates in Slack.",
        "npx", &["-y", "@modelcontextprotocol/server-slack"], &["SLACK_BOT_TOKEN", "SLACK_TEAM_ID"],
        "Provide both SLACK_BOT_TOKEN and SLACK_TEAM_ID in environment secrets."),
];

// -------------------------------------------------------- MCP JSON import

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedMcpImportServer {
    pub name: String,
    pub transport: BotMcpTransport,
    pub enabled: bool,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpJsonImportResult {
    pub ok: bool,
    pub servers: Vec<ParsedMcpImportServer>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

impl McpJsonImportResult {
    fn err(msg: impl Into<String>, warnings: Vec<String>) -> Self {
        Self { ok: false, servers: vec![], warnings, error: Some(msg.into()) }
    }
}

fn has_control_char(value: &str) -> bool { value.chars().any(|c| c.is_control() && c != '\t') }

fn validate_import_http_url(url: &str) -> Result<(), String> {
    if url.is_empty() { return Err("HTTP URL must not be empty.".into()); }
    if url.chars().any(char::is_whitespace) || has_control_char(url) {
        return Err("HTTP URL must not contain whitespace or control characters.".into());
    }
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return Err(format!("Rejected URL \"{url}\": only http:// and https:// endpoints are allowed."));
    }
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or("");
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.rsplit('@').next().unwrap_or(host).is_empty() {
        return Err(format!("HTTP URL \"{url}\" is missing a hostname."));
    }
    Ok(())
}

fn extract_string_record(raw: Option<&Value>, kind: &str, name: &str, warnings: &mut Vec<String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(val) = raw else { return out; };
    let Some(obj) = val.as_object() else {
        warnings.push(format!("Server \"{name}\": ignored non-object {kind} map."));
        return out;
    };
    for (k, v) in obj {
        let key = k.trim();
        if key.is_empty() || has_control_char(key) {
            warnings.push(format!("Server \"{name}\": skipped invalid {kind} key."));
            continue;
        }
        if kind == "header" && key.contains(':') {
            warnings.push(format!("Server \"{name}\": skipped header \"{key}\" containing \":\"."));
            continue;
        }
        if kind == "env" && key.contains('=') {
            warnings.push(format!("Server \"{name}\": skipped env key \"{key}\" containing \"=\"."));
            continue;
        }
        let Some(text) = v.as_str() else {
            warnings.push(format!("Server \"{name}\": skipped non-string {kind} value for \"{key}\"."));
            continue;
        };
        if text.contains(['\r', '\n', '\0']) {
            warnings.push(format!("Server \"{name}\": skipped {kind} \"{key}\" containing line breaks or null bytes."));
            continue;
        }
        out.insert(key.to_string(), text.to_string());
    }
    out
}

fn parse_single_mcp_entry(raw_name: &str, raw_obj: &Value, warnings: &mut Vec<String>) -> Option<ParsedMcpImportServer> {
    let name = raw_name.trim();
    if let Err(err) = mcp_tools::validate_mcp_server_name(name) { warnings.push(err); return None; }
    let Some(obj) = raw_obj.as_object() else {
        warnings.push(format!("Server \"{name}\": expected a JSON object configuration."));
        return None;
    };
    let enabled = obj.get("disabled").and_then(Value::as_bool).map(|d| !d)
        .unwrap_or_else(|| obj.get("enabled").and_then(Value::as_bool).unwrap_or(true));
    let raw_url = ["url", "serverUrl", "httpUrl"].iter().find_map(|k| obj.get(*k).and_then(Value::as_str)).map(str::trim).unwrap_or("");
    let raw_cmd = obj.get("command").and_then(Value::as_str).map(str::trim).unwrap_or("");
    let decl = ["transport", "type"].iter().find_map(|k| obj.get(*k).and_then(Value::as_str)).map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();

    let choose_http = match (!raw_url.is_empty(), !raw_cmd.is_empty()) {
        (true, true) => {
            let http = decl != "stdio";
            warnings.push(format!("Server \"{name}\" defines both url and command; using {}.", if http { "http" } else { "stdio" }));
            http
        }
        (true, false) => {
            if decl == "stdio" {
                warnings.push(format!("Server \"{name}\" declares stdio transport but provides a url instead of command."));
                return None;
            }
            true
        }
        (false, true) => {
            if matches!(decl.as_str(), "http" | "sse" | "streamable-http") {
                warnings.push(format!("Server \"{name}\" declares {decl} transport but is missing a url."));
                return None;
            }
            false
        }
        (false, false) => {
            warnings.push(format!("Server \"{name}\": must define either a url (http) or command (stdio)."));
            return None;
        }
    };

    if choose_http {
        if let Err(err) = validate_import_http_url(raw_url) {
            warnings.push(format!("Server \"{name}\": {err}"));
            return None;
        }
        return Some(ParsedMcpImportServer {
            name: name.to_string(), transport: BotMcpTransport::Http, enabled,
            url: Some(raw_url.to_string()),
            headers: extract_string_record(obj.get("headers"), "header", name, warnings),
            command: None, args: vec![], env: BTreeMap::new(),
        });
    }
    if raw_cmd.contains(['\r', '\n', '\0']) || has_control_char(raw_cmd) {
        warnings.push(format!("Server \"{name}\": command contains invalid control characters."));
        return None;
    }
    let mut args = Vec::new();
    if let Some(args_val) = obj.get("args") {
        if let Some(arr) = args_val.as_array() {
            for item in arr {
                let Some(text) = item.as_str() else {
                    warnings.push(format!("Server \"{name}\": skipped non-string argument in \"args\"."));
                    continue;
                };
                if text.contains(['\r', '\n', '\0']) {
                    warnings.push(format!("Server \"{name}\": rejected argument containing line breaks or null bytes."));
                    return None;
                }
                args.push(text.to_string());
            }
        } else {
            warnings.push(format!("Server \"{name}\": expected \"args\" to be an array of strings; ignored."));
        }
    }
    Some(ParsedMcpImportServer {
        name: name.to_string(), transport: BotMcpTransport::Stdio, enabled,
        url: None, headers: BTreeMap::new(), command: Some(raw_cmd.to_string()), args,
        env: extract_string_record(obj.get("env"), "env", name, warnings),
    })
}

fn collect_named_entries(container: Option<&Value>, warnings: &mut Vec<String>) -> Vec<(String, Value)> {
    let Some(container) = container else { return vec![]; };
    if let Some(arr) = container.as_array() {
        return arr.iter().enumerate().filter_map(|(idx, item)| {
            let Some(obj) = item.as_object() else {
                warnings.push(format!("Entry #{}: expected an object.", idx + 1));
                return None;
            };
            let raw_name = obj.get("name").and_then(Value::as_str).map(str::trim).unwrap_or("");
            if raw_name.is_empty() {
                warnings.push(format!("Entry #{}: missing required \"name\" field.", idx + 1));
                return None;
            }
            Some((raw_name.to_string(), item.clone()))
        }).collect();
    }
    if let Some(obj) = container.as_object() {
        return obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    }
    warnings.push("Expected an object map or array of MCP server definitions.".into());
    vec![]
}

pub fn parse_mcp_json_import(raw_json: &str) -> McpJsonImportResult {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() { return McpJsonImportResult::err("Paste MCP JSON configuration first.", vec![]); }
    let parsed: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(err) => return McpJsonImportResult::err(format!("Invalid JSON: {err}"), vec![]),
    };
    let mut warnings = Vec::new();
    let entries = if parsed.is_array() {
        collect_named_entries(Some(&parsed), &mut warnings)
    } else if let Some(obj) = parsed.as_object() {
        if let Some(v) = obj.get("mcpServers").or_else(|| obj.get("servers")) {
            collect_named_entries(Some(v), &mut warnings)
        } else if ["url", "serverUrl", "httpUrl", "command"].iter().any(|k| obj.contains_key(*k)) {
            let fallback = obj.get("name").and_then(Value::as_str).map(str::trim)
                .filter(|s| !s.is_empty()).unwrap_or("imported-mcp").to_string();
            vec![(fallback, parsed.clone())]
        } else {
            return McpJsonImportResult::err(
                "Unrecognized MCP JSON structure. Expected \"mcpServers\", \"servers\", or a server object with \"url\" or \"command\".",
                vec![],
            );
        }
    } else {
        return McpJsonImportResult::err("Expected a JSON object or array of MCP servers.", vec![]);
    };
    let (mut servers, mut seen) = (Vec::new(), HashSet::new());
    for (name, config) in entries {
        let Some(server) = parse_single_mcp_entry(&name, &config, &mut warnings) else { continue; };
        if !seen.insert(server.name.to_lowercase()) {
            warnings.push(format!("Skipped duplicate server name \"{}\".", server.name));
            continue;
        }
        servers.push(server);
    }
    if servers.is_empty() {
        let msg = if warnings.is_empty() { "No MCP servers found in JSON." } else { "No valid MCP servers could be imported." };
        return McpJsonImportResult::err(msg, warnings);
    }
    McpJsonImportResult { ok: true, servers, warnings, error: None }
}

// -------------------------------------------------- Redacted preview & copy

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RedactedMcpImportPreview {
    pub name: String,
    pub transport: BotMcpTransport,
    pub enabled: bool,
    pub url: Option<String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub header_names: Vec<String>,
    pub env_names: Vec<String>,
    pub has_secrets: bool,
    pub secret_key_count: usize,
}

fn redact_query(tail: &str) -> String {
    let Some(q_idx) = tail.find('?') else { return tail.to_string(); };
    let (before, qpart) = tail.split_at(q_idx + 1);
    let (query, frag) = qpart.find('#').map(|i| (&qpart[..i], &qpart[i..])).unwrap_or((qpart, ""));
    let redacted = query.split('&').filter(|p| !p.is_empty())
        .map(|p| format!("{}=***", p.split('=').next().unwrap_or(p))).collect::<Vec<_>>().join("&");
    format!("{before}{redacted}{frag}")
}

fn sanitize_url_for_preview(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_string(); };
    let (auth, tail) = rest.find(['/', '?', '#']).map(|i| (&rest[..i], &rest[i..])).unwrap_or((rest, ""));
    let host = match auth.rsplit_once('@') {
        Some((_, h)) => format!("***@{h}"),
        None => auth.to_string(),
    };
    format!("{scheme}://{host}{}", redact_query(tail))
}

pub fn redact_imported_server_for_preview(server: &ParsedMcpImportServer) -> RedactedMcpImportPreview {
    let header_names: Vec<String> = server.headers.keys().cloned().collect();
    let env_names: Vec<String> = server.env.keys().cloned().collect();
    let secret_key_count = header_names.len() + env_names.len();
    RedactedMcpImportPreview {
        name: server.name.clone(), transport: server.transport, enabled: server.enabled,
        url: server.url.as_deref().map(sanitize_url_for_preview),
        command: server.command.clone(), args: server.args.clone(),
        header_names, env_names, has_secrets: secret_key_count > 0, secret_key_count,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMcpInjectionDescription {
    pub headline: &'static str,
    pub detail: &'static str,
    pub supports_stdio: bool,
    pub supports_http: bool,
}

pub fn describe_agent_mcp_injection(agent: &str) -> AgentMcpInjectionDescription {
    let (headline, detail) = match agent {
        "pi" => (
            "One-shot env injection (MT_PI_BOT_TOOLS)",
            "Passes server config via MT_PI_BOT_TOOLS and deletes it from process.env immediately on startup so child shells do not inherit secrets and ~/.pi/ stays untouched.",
        ),
        "claude" => (
            "Temporary --mcp-config flag",
            "Writes a per-session temporary --mcp-config JSON file and removes it after exit without touching ~/.claude.json or ~/.claude/settings.json.",
        ),
        "codex" => (
            "Per-thread thread/start overrides",
            "Injects flat mcp_servers.* overrides during thread/start without editing ~/.codex/config.toml, and automatically skips stdio servers whose name conflicts with owner-configured servers.",
        ),
        _ => (
            "Per-session isolated MCP injection",
            "Injects enabled MCP servers per session without modifying global CLI configuration files.",
        ),
    };
    AgentMcpInjectionDescription { headline, detail, supports_stdio: true, supports_http: true }
}

// ---------------------------------------------- MCP secret masking + form

pub const MASKED_SECRET: &str = "••••••••";

pub fn mask_secret(value: &str) -> String {
    if value.is_empty() { String::new() } else { MASKED_SECRET.to_string() }
}

pub fn masked_secret_rows(summary: &BotMcpServerSummary) -> Vec<String> {
    summary.header_names.iter().chain(summary.env_names.iter())
        .map(|k| format!("{k}: {MASKED_SECRET}")).collect()
}

pub fn parse_key_value_lines(raw: &str, kind: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        let (key, value) = trimmed.split_once('=')
            .ok_or_else(|| format!("{kind} line {} must be KEY=VALUE.", idx + 1))?;
        let (key, value) = (key.trim(), value.trim());
        if key.is_empty() { return Err(format!("{kind} line {} is missing a key.", idx + 1)); }
        if has_control_char(key) || key.contains(['\r', '\n', '\0']) {
            return Err(format!("{kind} key \"{key}\" contains invalid control characters."));
        }
        if kind == "Header" && key.contains(':') { return Err(format!("Header name \"{key}\" cannot contain \":\".")); }
        if kind == "Env" && key.contains('=') { return Err(format!("Env name \"{key}\" cannot contain \"=\".")); }
        if value.contains(['\r', '\n', '\0']) {
            return Err(format!("{kind} value for \"{key}\" contains line breaks or null bytes."));
        }
        if !value.is_empty() { map.insert(key.to_string(), value.to_string()); }
    }
    Ok(map)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpFormDraft {
    pub name: String,
    pub transport: BotMcpTransport,
    pub url: String,
    pub command: String,
    pub args: String,
    pub enabled: bool,
    pub headers: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub replace_secrets: bool,
}

impl Default for McpFormDraft {
    fn default() -> Self {
        Self {
            name: String::new(), transport: BotMcpTransport::Stdio, url: String::new(),
            command: String::new(), args: String::new(), enabled: true,
            headers: BTreeMap::new(), env: BTreeMap::new(), replace_secrets: false,
        }
    }
}

fn secret_payload(map: &BTreeMap<String, String>, replace: bool) -> Option<BTreeMap<String, String>> {
    if !map.is_empty() { Some(map.clone()) } else if replace { Some(BTreeMap::new()) } else { None }
}

pub fn validate_mcp_form(bot_id: &str, draft: &McpFormDraft) -> Result<BotMcpServerUpsertInput, String> {
    let name = draft.name.trim();
    mcp_tools::validate_mcp_server_name(name)?;
    let (url, command, args) = match draft.transport {
        BotMcpTransport::Http => {
            let url = draft.url.trim();
            if url.is_empty() { return Err("HTTP URL is required for an HTTP MCP server.".into()); }
            mcp_tools::validate_http_url(url)?;
            (Some(url.to_string()), None, None)
        }
        BotMcpTransport::Stdio => {
            let cmd = draft.command.trim();
            if cmd.is_empty() { return Err("Command is required for a stdio MCP server.".into()); }
            if has_control_char(cmd) || cmd.contains(['\r', '\n', '\0']) {
                return Err("Command contains invalid control characters.".into());
            }
            (None, Some(cmd.to_string()), Some(parse_command_args(&draft.args)))
        }
    };
    Ok(BotMcpServerUpsertInput {
        bot_id: bot_id.to_string(), name: name.to_string(), transport: draft.transport,
        url, command, args, enabled: Some(draft.enabled),
        headers: secret_payload(&draft.headers, draft.replace_secrets),
        env: secret_payload(&draft.env, draft.replace_secrets),
        replace_secrets: draft.replace_secrets.then_some(true), remove_secret_keys: None,
    })
}

pub fn detect_mcp_tool_conflicts(servers: &[BotMcpServerSummary]) -> BTreeMap<String, String> {
    let (mut warnings, mut by_name, mut by_target) = (
        BTreeMap::<String, String>::new(),
        BTreeMap::<String, Vec<String>>::new(),
        BTreeMap::<String, Vec<String>>::new(),
    );
    for s in servers {
        by_name.entry(s.name.trim().to_lowercase()).or_default().push(s.name.clone());
        if !s.enabled { continue; }
        let target = match s.transport {
            BotMcpTransport::Http => s.url.as_deref().unwrap_or("").trim().to_lowercase(),
            BotMcpTransport::Stdio => {
                let cmd = s.command.as_deref().unwrap_or("").trim().to_lowercase();
                format!("{cmd} {}", s.args.join(" ").trim()).trim().to_string()
            }
        };
        if !target.is_empty() {
            by_target.entry(format!("{:?}:{target}", s.transport)).or_default().push(s.name.clone());
        }
    }
    for names in by_name.values().filter(|v| v.len() > 1) {
        let joined = names.join(", ");
        for n in names { warnings.insert(n.clone(), format!("Duplicate server name ({joined})")); }
    }
    for names in by_target.values().filter(|v| v.len() > 1) {
        for n in names {
            if warnings.contains_key(n) { continue; }
            let others: Vec<&str> = names.iter().filter(|o| o.as_str() != n.as_str()).map(String::as_str).collect();
            warnings.insert(n.clone(), format!("Shares target with {}", others.join(", ")));
        }
    }
    warnings
}
