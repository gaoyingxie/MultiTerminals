//! Read-only local MCP server discovery from owner Claude and Codex config files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::BotMcpTransport;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalMcpServerCandidate {
    pub name: String,
    pub source_app: String,
    pub source_path: String,
    pub transport: BotMcpTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub header_names: Vec<String>,
    #[serde(default)]
    pub env_names: Vec<String>,
}

#[derive(Default)]
pub(super) struct CodexParsedServer {
    pub url: Option<String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub header_names: BTreeSet<String>,
    pub env_names: BTreeSet<String>,
}

pub fn discover_local_mcp_servers() -> Vec<LocalMcpServerCandidate> {
    let home = mt_host::paths::home_dir();
    if home.trim().is_empty() { return Vec::new(); }
    discover_local_mcp_servers_from_home(Path::new(&home))
}

pub fn discover_local_mcp_servers_from_home(home_dir: &Path) -> Vec<LocalMcpServerCandidate> {
    let mut out = Vec::new();
    out.extend(discover_claude_mcp_file(&home_dir.join(".claude.json")));
    out.extend(discover_claude_mcp_file(&home_dir.join(".claude").join("settings.json")));
    out.extend(discover_codex_mcp_file(&home_dir.join(".codex").join("config.toml")));
    out.sort_by(|a, b| {
        a.source_app.cmp(&b.source_app)
            .then_with(|| a.source_path.cmp(&b.source_path))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

fn json_object_keys(obj: &serde_json::Map<String, serde_json::Value>, field: &str) -> Vec<String> {
    obj.get(field)
        .and_then(|v| v.as_object())
        .map(|m| m.keys().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect::<BTreeSet<_>>().into_iter().collect())
        .unwrap_or_default()
}

fn discover_claude_mcp_file(path: &Path) -> Vec<LocalMcpServerCandidate> {
    let Ok(raw) = fs::read_to_string(path) else { return Vec::new() };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(raw.strip_prefix('\u{feff}').unwrap_or(&raw)) else {
        return Vec::new();
    };
    let Some(servers) = json.get("mcpServers").and_then(|v| v.as_object()) else { return Vec::new() };
    let source_path = crate::skills_mount::display_clean_path(path);
    let mut out = Vec::new();
    for (name, val) in servers {
        let trimmed_name = name.trim();
        let Some(obj) = (!trimmed_name.is_empty()).then(|| val.as_object()).flatten() else { continue };
        let non_empty_str = |k: &str| obj.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        if let Some(cmd) = non_empty_str("command") {
            let args = obj.get("args").and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|i| i.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            out.push(LocalMcpServerCandidate {
                name: trimmed_name.into(), source_app: "claude".into(), source_path: source_path.clone(),
                transport: BotMcpTransport::Stdio, url: None, command: Some(cmd), args,
                header_names: Vec::new(), env_names: json_object_keys(obj, "env"),
            });
        } else if let Some(u) = non_empty_str("url") {
            out.push(LocalMcpServerCandidate {
                name: trimmed_name.into(), source_app: "claude".into(), source_path: source_path.clone(),
                transport: BotMcpTransport::Http, url: Some(u), command: None, args: Vec::new(),
                header_names: json_object_keys(obj, "headers"), env_names: Vec::new(),
            });
        }
    }
    out
}

fn discover_codex_mcp_file(path: &Path) -> Vec<LocalMcpServerCandidate> {
    let Ok(raw) = fs::read_to_string(path) else { return Vec::new() };
    let source_path = crate::skills_mount::display_clean_path(path);
    let mut out = Vec::new();
    for (name, parsed) in parse_codex_servers(&raw) {
        let trimmed = name.trim();
        if trimmed.is_empty() { continue; }
        if let Some(cmd) = parsed.command {
            out.push(LocalMcpServerCandidate {
                name: trimmed.into(), source_app: "codex".into(), source_path: source_path.clone(),
                transport: BotMcpTransport::Stdio, url: None, command: Some(cmd), args: parsed.args,
                header_names: Vec::new(), env_names: parsed.env_names.into_iter().collect(),
            });
        } else if let Some(url) = parsed.url {
            out.push(LocalMcpServerCandidate {
                name: trimmed.into(), source_app: "codex".into(), source_path: source_path.clone(),
                transport: BotMcpTransport::Http, url: Some(url), command: None, args: Vec::new(),
                header_names: parsed.header_names.into_iter().collect(), env_names: Vec::new(),
            });
        }
    }
    out
}

/// Unified read-only parser for Codex `config.toml` `mcp_servers.*` tables (shared by
/// conflict detection in `inject.rs` and local MCP candidate discovery).
pub(super) fn parse_codex_servers(toml_content: &str) -> BTreeMap<String, CodexParsedServer> {
    let content = toml_content.strip_prefix('\u{feff}').unwrap_or(toml_content);
    let mut servers: BTreeMap<String, CodexParsedServer> = BTreeMap::new();
    let mut current_section: Vec<String> = Vec::new();
    let (mut in_ml_basic, mut in_ml_literal) = (false, false);
    let mut pending_array: Option<(String, String)> = None;

    for raw_line in content.lines() {
        if in_ml_basic {
            if raw_line.contains("\"\"\"") { in_ml_basic = false; }
            continue;
        }
        if in_ml_literal {
            if raw_line.contains("'''") { in_ml_literal = false; }
            continue;
        }
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() { continue; }

        if let Some((server_name, mut buf)) = pending_array.take() {
            buf.push(' ');
            buf.push_str(line);
            if toml_brackets_balanced(&buf) {
                servers.entry(server_name).or_default().args = parse_toml_string_array(&buf);
            } else {
                pending_array = Some((server_name, buf));
            }
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let inner = if line.starts_with("[[") && line.ends_with("]]") { &line[2..line.len() - 2] } else { &line[1..line.len() - 1] };
            current_section = split_toml_key_path(inner);
            continue;
        }
        let Some((lhs, rhs)) = split_toml_assignment(line) else { continue };
        let rhs_trim = rhs.trim();
        if rhs_trim.starts_with("\"\"\"") && !rhs_trim[3..].contains("\"\"\"") { in_ml_basic = true; continue; }
        if rhs_trim.starts_with("'''") && !rhs_trim[3..].contains("'''") { in_ml_literal = true; continue; }

        let key_parts = split_toml_key_path(lhs);
        if key_parts.is_empty() { continue; }
        let mut full_path = Vec::with_capacity(current_section.len() + key_parts.len());
        full_path.extend(current_section.iter().cloned());
        full_path.extend(key_parts);
        if full_path.first().map(String::as_str) != Some("mcp_servers") { continue; }

        if full_path.len() == 2 && rhs_trim.starts_with('{') {
            apply_codex_inline_server(&full_path[1], rhs_trim, &mut servers);
        } else if full_path.len() == 3 {
            let (server_name, field) = (&full_path[1], full_path[2].as_str());
            match field {
                "command" => if let Some(cmd) = parse_toml_command_scalar(rhs_trim) {
                    servers.entry(server_name.clone()).or_default().command = Some(cmd);
                },
                "url" => if let Some(url) = parse_toml_string_scalar(rhs_trim) {
                    servers.entry(server_name.clone()).or_default().url = Some(url);
                },
                "args" if rhs_trim.starts_with('[') => {
                    if toml_brackets_balanced(rhs_trim) {
                        servers.entry(server_name.clone()).or_default().args = parse_toml_string_array(rhs_trim);
                    } else {
                        pending_array = Some((server_name.clone(), rhs_trim.to_string()));
                    }
                }
                "env" if rhs_trim.starts_with('{') => {
                    servers.entry(server_name.clone()).or_default().env_names.extend(extract_toml_inline_table_keys(rhs_trim));
                }
                "http_headers" | "headers" | "env_http_headers" if rhs_trim.starts_with('{') => {
                    servers.entry(server_name.clone()).or_default().header_names.extend(extract_toml_inline_table_keys(rhs_trim));
                }
                _ => {}
            }
        } else if full_path.len() >= 4 {
            let subkey = full_path[3].trim();
            if subkey.is_empty() { continue; }
            match full_path[2].as_str() {
                "env" => { servers.entry(full_path[1].clone()).or_default().env_names.insert(subkey.into()); }
                "http_headers" | "headers" | "env_http_headers" => {
                    servers.entry(full_path[1].clone()).or_default().header_names.insert(subkey.into());
                }
                _ => {}
            }
        }
    }
    servers
}

/// Shared unquoted TOML character scanner — invokes `f(byte_idx, ch)` only for characters
/// outside single/double-quoted TOML string literals. Returning `true` stops scanning early.
fn scan_toml_unquoted(src: &str, mut f: impl FnMut(usize, char) -> bool) {
    let (mut in_double, mut in_single, mut escaped) = (false, false, false);
    for (idx, ch) in src.char_indices() {
        if in_double {
            if escaped { escaped = false; }
            else if ch == '\\' { escaped = true; }
            else if ch == '"' { in_double = false; }
        } else if in_single {
            if ch == '\'' { in_single = false; }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                _ if f(idx, ch) => return,
                _ => {}
            }
        }
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut end = line.len();
    scan_toml_unquoted(line, |idx, ch| {
        if ch == '#' { end = idx; true } else { false }
    });
    &line[..end]
}

fn split_toml_assignment(line: &str) -> Option<(&str, &str)> {
    let mut eq = None;
    scan_toml_unquoted(line, |idx, ch| {
        if ch == '=' { eq = Some(idx); true } else { false }
    });
    eq.map(|i| (&line[..i], &line[i + 1..]))
}

fn toml_brackets_balanced(raw: &str) -> bool {
    let mut depth = 0i32;
    scan_toml_unquoted(raw, |_, ch| {
        if ch == '[' { depth += 1; } else if ch == ']' { depth -= 1; }
        false
    });
    depth <= 0
}

fn split_toml_top_level_commas(inner: &str) -> Vec<&str> {
    let (mut entries, mut start, mut depth) = (Vec::new(), 0usize, 0usize);
    scan_toml_unquoted(inner, |idx, ch| {
        match ch {
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => { entries.push(&inner[start..idx]); start = idx + 1; }
            _ => {}
        }
        false
    });
    entries.push(&inner[start..]);
    entries
}

fn split_toml_key_path(raw: &str) -> Vec<String> {
    let (mut parts, mut current) = (Vec::new(), String::new());
    let (mut in_double, mut in_single, mut escaped, mut had_quotes) = (false, false, false, false);
    let flush = |parts: &mut Vec<String>, current: &mut String, had_quotes: &mut bool| {
        if *had_quotes {
            parts.push(std::mem::take(current));
            *had_quotes = false;
        } else {
            let trimmed = current.trim();
            if !trimmed.is_empty() { parts.push(trimmed.to_string()); }
            current.clear();
        }
    };
    for ch in raw.chars() {
        if in_double {
            if escaped { current.push(ch); escaped = false; }
            else if ch == '\\' { escaped = true; }
            else if ch == '"' { in_double = false; }
            else { current.push(ch); }
        } else if in_single {
            if ch == '\'' { in_single = false; } else { current.push(ch); }
        } else {
            match ch {
                '"' => { in_double = true; had_quotes = true; }
                '\'' => { in_single = true; had_quotes = true; }
                '.' => flush(&mut parts, &mut current, &mut had_quotes),
                _ => current.push(ch),
            }
        }
    }
    flush(&mut parts, &mut current, &mut had_quotes);
    parts
}

fn apply_codex_inline_server(server_name: &str, rhs: &str, servers: &mut BTreeMap<String, CodexParsedServer>) {
    let inner = rhs.trim().strip_prefix('{').and_then(|s| s.strip_suffix('}')).unwrap_or(rhs);
    let parsed = servers.entry(server_name.to_string()).or_default();
    for entry in split_toml_top_level_commas(inner) {
        let Some((k, v)) = split_toml_assignment(entry.trim()) else { continue };
        let parts = split_toml_key_path(k);
        if parts.len() != 1 { continue; }
        let v_trim = v.trim();
        match parts[0].as_str() {
            "command" => if let Some(cmd) = parse_toml_command_scalar(v_trim) { parsed.command = Some(cmd); },
            "url" => if let Some(url) = parse_toml_string_scalar(v_trim) { parsed.url = Some(url); },
            "args" if v_trim.starts_with('[') => parsed.args = parse_toml_string_array(v_trim),
            "env" if v_trim.starts_with('{') => parsed.env_names.extend(extract_toml_inline_table_keys(v_trim)),
            "http_headers" | "headers" | "env_http_headers" if v_trim.starts_with('{') => {
                parsed.header_names.extend(extract_toml_inline_table_keys(v_trim));
            }
            _ => {}
        }
    }
}

fn parse_toml_command_scalar(raw: &str) -> Option<String> {
    parse_toml_string_scalar(raw).or_else(|| {
        let t = raw.trim();
        (!t.is_empty() && !t.starts_with('"') && !t.starts_with('\'')).then(|| t.to_string())
    })
}

fn parse_toml_string_scalar(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let unescaped = unescape_toml_basic(inner);
        let t = unescaped.trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    if let Some(inner) = trimmed.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        let t = inner.trim();
        return (!t.is_empty()).then(|| t.to_string());
    }
    None
}

fn unescape_toml_basic(raw: &str) -> String {
    let (mut out, mut chars) = (String::with_capacity(raw.len()), raw.chars());
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(match next { 'n' => '\n', 'r' => '\r', 't' => '\t', other => other });
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let inner = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(trimmed);
    split_toml_top_level_commas(inner).into_iter().filter_map(parse_toml_string_scalar).collect()
}

fn extract_toml_inline_table_keys(rhs: &str) -> BTreeSet<String> {
    let inner = rhs.trim().strip_prefix('{').and_then(|s| s.strip_suffix('}')).unwrap_or(rhs);
    split_toml_top_level_commas(inner)
        .into_iter()
        .filter_map(|e| split_toml_assignment(e.trim()).and_then(|(k, _)| split_toml_key_path(k).into_iter().next()))
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .collect()
}
