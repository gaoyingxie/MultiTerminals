//! MCP server and skill capability normalization across Pi, Claude, and Codex.

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::util::compile_regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatMcpServerStatus { Connected, Failed, AuthRequired, Starting, Configured, Unknown }

impl ChatMcpServerStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected", Self::Failed => "failed", Self::AuthRequired => "auth_required",
            Self::Starting => "starting", Self::Configured => "configured", Self::Unknown => "unknown",
        }
    }
    pub fn parse(value: &str) -> Self {
        match value {
            "connected" => Self::Connected, "failed" => Self::Failed, "auth_required" => Self::AuthRequired,
            "starting" => Self::Starting, "configured" => Self::Configured, _ => Self::Unknown,
        }
    }
    fn rank(self) -> u8 {
        match self { Self::Connected => 5, Self::Failed => 4, Self::AuthRequired => 3, Self::Starting => 2, Self::Configured => 1, Self::Unknown => 0 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMcpServerInfo {
    pub name: String,
    pub status: ChatMcpServerStatus,
    #[serde(skip_serializing_if = "Option::is_none")] pub transport: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub tool_count: Option<u64>,
}

impl ChatMcpServerInfo {
    pub fn new(name: impl Into<String>, status: ChatMcpServerStatus) -> Self {
        Self { name: name.into(), status, transport: None, scope: None, description: None, error: None, tool_count: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatSkillInfo {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub scope: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatCapabilities {
    #[serde(default)] pub mcp_servers: Vec<ChatMcpServerInfo>,
    #[serde(default)] pub skills: Vec<ChatSkillInfo>,
}

fn trim_val(v: Option<&Value>) -> String { v.and_then(Value::as_str).map(str::trim).unwrap_or("").into() }
fn opt_trim(s: Option<&String>) -> Option<String> { s.map(|v| v.trim()).filter(|v| !v.is_empty()).map(str::to_string) }
fn merge_key(name: &str) -> String { name.replace('-', "_") }
fn preferred_name(a: &str, b: &str) -> String { if a == b || a.contains('-') || !b.contains('-') { a.into() } else { b.into() } }
fn first_text(a: Option<&String>, b: Option<&String>) -> Option<String> {
    a.filter(|s| !s.is_empty()).or_else(|| b.filter(|s| !s.is_empty())).cloned()
}

fn clean_server(raw: &ChatMcpServerInfo) -> Option<ChatMcpServerInfo> {
    let name = raw.name.trim();
    if name.is_empty() { return None; }
    Some(ChatMcpServerInfo {
        name: name.into(),
        status: raw.status,
        transport: raw.transport.as_deref().filter(|t| matches!(*t, "stdio" | "http")).map(str::to_string),
        scope: opt_trim(raw.scope.as_ref()),
        description: opt_trim(raw.description.as_ref()),
        error: opt_trim(raw.error.as_ref()),
        tool_count: raw.tool_count,
    })
}

fn clean_skill(raw: &ChatSkillInfo) -> Option<ChatSkillInfo> {
    let name = raw.name.trim();
    if name.is_empty() { return None; }
    Some(ChatSkillInfo { name: name.into(), description: opt_trim(raw.description.as_ref()), scope: opt_trim(raw.scope.as_ref()) })
}

pub fn parse_pi_mcp_section(section_text: &str) -> Vec<ChatMcpServerInfo> {
    if section_text.is_empty() { return Vec::new(); }
    static ROW: OnceLock<Option<Regex>> = OnceLock::new();
    let Some(row_re) = ROW.get_or_init(|| compile_regex(r"^`?([^`()]+?)`?(?:\s*\(([^)]*)\))?(?:\s*[:：]\s*(.*))?$")).as_ref() else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for raw_line in section_text.split('\n') {
        let line = raw_line.trim();
        if !line.starts_with(['-', '*', '•']) { continue; }
        let body = line.trim_start_matches(['-', '*', '•']).trim();
        if body.starts_with('…') || body.starts_with("...") { continue; }
        let Some(caps) = row_re.captures(body) else { continue; };
        let name = caps.get(1).map_or("", |m| m.as_str().trim())
            .trim_matches(['*', '_', '`']).trim_start_matches("mcp__").trim();
        if name.is_empty() || name.starts_with('…') || name.starts_with("...") { continue; }
        let mut info = ChatMcpServerInfo::new(name, ChatMcpServerStatus::Connected);
        let desc = caps.get(3).map_or("", |m| m.as_str().trim());
        if !desc.is_empty() { info.description = Some(desc.into()); }
        rows.push(info);
    }
    merge_mcp_servers(&[rows])
}

pub fn extract_mcp_from_tools(tools: &[Value]) -> Vec<ChatMcpServerInfo> {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for tool in tools {
        let name = tool.as_object().map(|o| trim_val(o.get("name"))).unwrap_or_default();
        if let Some((server, tool_name)) = name.strip_prefix("mcp__").and_then(|r| r.split_once("__")) {
            if !server.is_empty() && !tool_name.is_empty() { *counts.entry(server.into()).or_insert(0) += 1; }
        }
    }
    let rows = counts.into_iter().map(|(name, n)| {
        let mut info = ChatMcpServerInfo::new(name, ChatMcpServerStatus::Connected);
        info.tool_count = Some(n);
        info
    }).collect();
    merge_mcp_servers(&[rows])
}

fn claude_status(raw: &str) -> Option<ChatMcpServerStatus> {
    use ChatMcpServerStatus as S;
    match raw.trim().to_ascii_lowercase().as_str() {
        "connected" => Some(S::Connected),
        "pending" | "connecting" => Some(S::Starting),
        "needs-auth" | "needs_auth" | "auth_required" => Some(S::AuthRequired),
        "failed" | "error" | "disconnected" => Some(S::Failed),
        "disabled" => None,
        _ => Some(S::Unknown),
    }
}

pub fn parse_claude_mcp_servers(raw: &Value) -> Vec<ChatMcpServerInfo> {
    let Some(list) = raw.as_array() else { return Vec::new(); };
    list.iter().filter_map(|v| {
        if let Some(name) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return Some(ChatMcpServerInfo::new(name, ChatMcpServerStatus::Unknown));
        }
        let o = v.as_object()?;
        let name = match trim_val(o.get("name")) { s if !s.is_empty() => s, _ => trim_val(o.get("server")) };
        if name.is_empty() { return None; }
        let status = claude_status(&trim_val(o.get("status")))?;
        let mut info = ChatMcpServerInfo::new(name, status);
        info.transport = o.get("transport").and_then(Value::as_str).filter(|t| matches!(*t, "stdio" | "http")).map(str::to_string);
        let err = trim_val(o.get("error"));
        if !err.is_empty() { info.error = Some(err); }
        Some(info)
    }).collect()
}

fn codex_status(raw: &str) -> Option<ChatMcpServerStatus> {
    use ChatMcpServerStatus as S;
    match raw.trim() {
        "connected" | "ready" => Some(S::Connected),
        "starting" => Some(S::Starting),
        "authenticationRequired" | "authentication_required" | "auth_required" => Some(S::AuthRequired),
        "failed" => Some(S::Failed),
        "notStarted" | "not_started" => Some(S::Configured),
        "disabled" | "cancelled" => None,
        _ => Some(S::Unknown),
    }
}

struct CodexRowRaw { name: String, tool_count: Option<u64>, error: Option<String>, raw_status: String, status: Option<ChatMcpServerStatus> }

fn codex_row_raw(value: &Value) -> Option<CodexRowRaw> {
    let o = value.as_object()?;
    let name = ["name", "server", "id"].iter().map(|k| trim_val(o.get(*k))).find(|s| !s.is_empty())?;
    let tool_count = o.get("tools").and_then(Value::as_object).map(|t| t.len() as u64);
    let err_of = |k: &str| {
        let d = trim_val(o.get(k));
        if !d.is_empty() { d } else { o.get(k).and_then(Value::as_object).map(|m| trim_val(m.get("message"))).unwrap_or_default() }
    };
    let error = match err_of("error") { s if !s.is_empty() => Some(s), _ => Some(err_of("toolsError")).filter(|s| !s.is_empty()) };
    let raw_status = o.get("runtimeStatus").or_else(|| o.get("status")).and_then(Value::as_str).unwrap_or("").to_string();
    let status = codex_status(&raw_status);
    Some(CodexRowRaw { name, tool_count, error, raw_status, status })
}

fn codex_rows(result: &Value) -> &[Value] {
    if let Some(items) = result.as_array() { return items; }
    if let Some(o) = result.as_object() {
        for key in ["data", "servers", "mcpServers", "items"] {
            if let Some(items) = o.get(key).and_then(Value::as_array) { return items; }
        }
    }
    &[]
}

pub fn parse_codex_mcp_servers(result: &Value) -> Vec<ChatMcpServerInfo> {
    let rows = codex_rows(result).iter().filter_map(|v| {
        let r = codex_row_raw(v)?;
        let mut info = ChatMcpServerInfo::new(r.name, r.status?);
        info.tool_count = r.tool_count;
        info.error = r.error;
        Some(info)
    }).collect();
    merge_mcp_servers(&[rows])
}

pub fn apply_codex_mcp_status_update(current: &[ChatMcpServerInfo], params: &Value) -> Vec<ChatMcpServerInfo> {
    let base: Vec<ChatMcpServerInfo> = current.iter().filter_map(clean_server).collect();
    let Some(po) = params.as_object() else { return sort_servers(base); };
    let source = po.get("server").filter(|v| v.is_object())
        .or_else(|| po.get("mcpServer").filter(|v| v.is_object()))
        .unwrap_or(params);
    let Some(raw) = codex_row_raw(source) else { return sort_servers(base); };
    let (removed, cancelled, key) = (raw.status.is_none(), raw.raw_status == "cancelled", merge_key(&raw.name));
    let (mut next, mut found) = (Vec::new(), false);
    for entry in base {
        if merge_key(&entry.name) != key { next.push(entry); continue; }
        found = true;
        if removed { if cancelled { next.push(entry); } continue; }
        next.push(ChatMcpServerInfo {
            status: raw.status.unwrap_or(ChatMcpServerStatus::Configured),
            error: raw.error.clone(),
            tool_count: raw.tool_count.or(entry.tool_count),
            ..entry
        });
    }
    if !found && !removed {
        let mut info = ChatMcpServerInfo::new(raw.name, raw.status.unwrap_or(ChatMcpServerStatus::Configured));
        info.error = raw.error;
        info.tool_count = raw.tool_count;
        next.push(info);
    }
    sort_servers(next)
}

fn sort_servers(mut rows: Vec<ChatMcpServerInfo>) -> Vec<ChatMcpServerInfo> {
    rows.sort_by(|a, b| a.name.cmp(&b.name));
    rows
}

fn merge_server(a: &ChatMcpServerInfo, b: &ChatMcpServerInfo) -> ChatMcpServerInfo {
    let (w, l) = if b.status.rank() > a.status.rank() { (b, a) } else { (a, b) };
    ChatMcpServerInfo {
        name: preferred_name(&a.name, &b.name),
        status: w.status,
        transport: w.transport.clone().or_else(|| l.transport.clone()),
        scope: first_text(w.scope.as_ref(), l.scope.as_ref()),
        description: first_text(w.description.as_ref(), l.description.as_ref()),
        error: first_text(w.error.as_ref(), l.error.as_ref()),
        tool_count: match (w.tool_count, l.tool_count) {
            (Some(x), Some(y)) => Some(x.max(y)),
            (x, y) => x.or(y),
        },
    }
}

pub fn merge_mcp_servers(lists: &[Vec<ChatMcpServerInfo>]) -> Vec<ChatMcpServerInfo> {
    let mut by_key: BTreeMap<String, ChatMcpServerInfo> = BTreeMap::new();
    for entry in lists.iter().flatten().filter_map(clean_server) {
        by_key.entry(merge_key(&entry.name))
            .and_modify(|cur| *cur = merge_server(cur, &entry))
            .or_insert(entry);
    }
    sort_servers(by_key.into_values().collect())
}

pub fn merge_skills(lists: &[Vec<ChatSkillInfo>]) -> Vec<ChatSkillInfo> {
    let mut by_name: BTreeMap<String, ChatSkillInfo> = BTreeMap::new();
    for entry in lists.iter().flatten().filter_map(clean_skill) {
        by_name.entry(entry.name.clone())
            .and_modify(|cur| {
                cur.description = first_text(cur.description.as_ref(), entry.description.as_ref());
                cur.scope = first_text(cur.scope.as_ref(), entry.scope.as_ref());
            })
            .or_insert(entry);
    }
    by_name.into_values().collect()
}

pub fn format_capability_summary(caps: &ChatCapabilities) -> String {
    match (caps.mcp_servers.len(), caps.skills.len()) {
        (0, 0) => String::new(),
        (m, 0) => format!("MCP {m}"),
        (0, s) => format!("Skills {s}"),
        (m, s) => format!("MCP {m} · Skills {s}"),
    }
}

pub fn skill_slash_command(agent: &str, skill_name: &str) -> String {
    let name = skill_name.trim();
    if agent == "pi" { format!("/skill:{name} ") } else { format!("/{name} ") }
}

pub fn skills_from_commands(agent: &str, commands: &[super::types::ChatCommand]) -> Vec<ChatSkillInfo> {
    let mut seen = HashSet::new();
    commands.iter().filter(|c| c.source == "skill").filter_map(|c| {
        let raw = if agent == "pi" { c.name.strip_prefix("skill:").unwrap_or(&c.name) } else { &c.name };
        let name = raw.trim();
        if name.is_empty() || !seen.insert(name.to_string()) { return None; }
        let desc = c.description.trim();
        Some(ChatSkillInfo { name: name.into(), description: (!desc.is_empty()).then(|| desc.into()), scope: None })
    }).collect()
}

pub fn filter_capabilities(
    query: &str, servers: &[ChatMcpServerInfo], skills: &[ChatSkillInfo],
) -> (Vec<ChatMcpServerInfo>, Vec<ChatSkillInfo>) {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() { return (servers.to_vec(), skills.to_vec()); }
    let has = |v: &str| v.to_lowercase().contains(&needle);
    let fs = servers.iter().filter(|s| {
        has(&s.name) || has(s.status.as_str())
            || [s.description.as_deref(), s.transport.as_deref(), s.scope.as_deref(), s.error.as_deref()].into_iter().flatten().any(has)
    }).cloned().collect();
    let fk = skills.iter().filter(|s| {
        has(&s.name) || [s.description.as_deref(), s.scope.as_deref()].into_iter().flatten().any(has)
    }).cloned().collect();
    (fs, fk)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pi_mcp_section_parses_bullets_and_skips_notices() {
        let text = "- docs (configured): Documentation server\n- `vs-debug` (on-demand): VS debugger\n- … 3 more servers; find their tools with searchTools()\nProse line: not a server";
        let rows = parse_pi_mcp_section(text);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "docs");
        assert_eq!(rows[0].description.as_deref(), Some("Documentation server"));
        assert_eq!(rows[1].name, "vs-debug");
        assert_eq!(rows[1].status, ChatMcpServerStatus::Connected);
    }

    #[test]
    fn tools_extract_counts_per_server_and_merges_names() {
        let tools = vec![
            json!({"name": "mcp__vs_debug__launch"}),
            json!({"name": "mcp__vs_debug__attach"}),
            json!({"name": "bash"}),
            json!({"name": "mcp__broken"}),
        ];
        let from_tools = extract_mcp_from_tools(&tools);
        assert_eq!(from_tools.len(), 1);
        assert_eq!(from_tools[0].tool_count, Some(2));
        let config = vec![ChatMcpServerInfo::new(
            "vs-debug",
            ChatMcpServerStatus::Configured,
        )];
        let merged = merge_mcp_servers(&[config, from_tools]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].name, "vs-debug");
        assert_eq!(merged[0].status, ChatMcpServerStatus::Connected);
        assert_eq!(merged[0].tool_count, Some(2));
    }

    #[test]
    fn claude_status_words_map_and_disabled_is_dropped() {
        let raw = json!([
            {"name": "a", "status": "connected", "transport": "http"},
            {"name": "b", "status": "needs-auth", "error": "login"},
            {"name": "c", "status": "disabled"},
            "bare",
            {"name": "d", "status": "weird"},
        ]);
        let rows = parse_claude_mcp_servers(&raw);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].status, ChatMcpServerStatus::Connected);
        assert_eq!(rows[0].transport.as_deref(), Some("http"));
        assert_eq!(rows[1].status, ChatMcpServerStatus::AuthRequired);
        assert_eq!(rows[2].name, "bare");
        assert_eq!(rows[2].status, ChatMcpServerStatus::Unknown);
        assert_eq!(rows[3].status, ChatMcpServerStatus::Unknown);
    }

    #[test]
    fn codex_list_and_status_update() {
        let result = json!({
            "data": [
                {"name": "one", "runtimeStatus": "ready", "tools": {"a": {}, "b": {}}},
                {"name": "two", "status": "disabled"},
                {"name": "three", "status": "notStarted"},
            ]
        });
        let rows = parse_codex_mcp_servers(&result);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "one");
        assert_eq!(rows[0].tool_count, Some(2));
        assert_eq!(rows[1].name, "three");
        assert_eq!(rows[1].status, ChatMcpServerStatus::Configured);

        let updated = apply_codex_mcp_status_update(
            &rows,
            &json!({"server": {"name": "one", "runtimeStatus": "failed", "error": "boom"}}),
        );
        assert_eq!(updated[0].status, ChatMcpServerStatus::Failed);
        assert_eq!(updated[0].error.as_deref(), Some("boom"));
        assert_eq!(updated[0].tool_count, Some(2));
        let disabled = apply_codex_mcp_status_update(
            &updated,
            &json!({"server": {"name": "one", "runtimeStatus": "disabled"}}),
        );
        assert_eq!(disabled.len(), 1);
        assert_eq!(disabled[0].name, "three");
        let cancelled = apply_codex_mcp_status_update(
            &updated,
            &json!({"server": {"name": "one", "runtimeStatus": "cancelled"}}),
        );
        assert_eq!(cancelled.len(), 2);
        assert_eq!(cancelled[0].status, ChatMcpServerStatus::Failed);
        let added = apply_codex_mcp_status_update(
            &rows,
            &json!({"name": "new", "runtimeStatus": "authenticationRequired"}),
        );
        assert_eq!(added.len(), 3);
    }

    #[test]
    fn merge_keeps_better_status_and_fills_missing_fields() {
        let a = ChatMcpServerInfo {
            name: "srv-x".into(),
            status: ChatMcpServerStatus::Configured,
            transport: None,
            scope: Some("project".into()),
            description: None,
            error: None,
            tool_count: Some(1),
        };
        let b = ChatMcpServerInfo {
            name: "srv_x".into(),
            status: ChatMcpServerStatus::Connected,
            transport: Some("stdio".into()),
            scope: None,
            description: Some("preferred".into()),
            error: None,
            tool_count: Some(3),
        };
        let merged = merge_mcp_servers(&[vec![a], vec![b]]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].name, "srv-x");
        assert_eq!(merged[0].status, ChatMcpServerStatus::Connected);
        assert_eq!(merged[0].scope.as_deref(), Some("project"));
        assert_eq!(merged[0].tool_count, Some(3));
        assert_eq!(merged[0].transport.as_deref(), Some("stdio"));
    }

    #[test]
    fn skills_merge_by_name_with_first_description() {
        let a = ChatSkillInfo {
            name: "deploy".into(),
            description: Some("first".into()),
            scope: None,
        };
        let b = ChatSkillInfo {
            name: "deploy".into(),
            description: Some("second".into()),
            scope: Some("project".into()),
        };
        let merged = merge_skills(&[vec![a], vec![b]]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].description.as_deref(), Some("first"));
        assert_eq!(merged[0].scope.as_deref(), Some("project"));
    }

    #[test]
    fn summary_and_skill_commands() {
        let mut caps = ChatCapabilities::default();
        assert_eq!(format_capability_summary(&caps), "");
        caps.mcp_servers.push(ChatMcpServerInfo::new(
            "a",
            ChatMcpServerStatus::Connected,
        ));
        assert_eq!(format_capability_summary(&caps), "MCP 1");
        caps.skills.push(ChatSkillInfo {
            name: "s".into(),
            description: None,
            scope: None,
        });
        assert_eq!(format_capability_summary(&caps), "MCP 1 · Skills 1");
        assert_eq!(skill_slash_command("pi", "deploy"), "/skill:deploy ");
        assert_eq!(skill_slash_command("claude", "deploy"), "/deploy ");
        assert_eq!(skill_slash_command("codex", " deploy "), "/deploy ");
    }

    #[test]
    fn skills_from_commands_strips_pi_prefix() {
        let commands = vec![
            crate::model::types::ChatCommand {
                name: "skill:deploy".into(),
                description: "Deploy app".into(),
                source: "skill".into(),
                argument_hint: None,
            },
            crate::model::types::ChatCommand {
                name: "other".into(),
                description: String::new(),
                source: "prompt".into(),
                argument_hint: None,
            },
        ];
        let skills = skills_from_commands("pi", &commands);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "deploy");
        assert_eq!(skills[0].description.as_deref(), Some("Deploy app"));
    }

    #[test]
    fn filter_capabilities_matches_names_descriptions_and_status() {
        let mut alpha = ChatMcpServerInfo::new("alpha", ChatMcpServerStatus::Connected);
        alpha.description = Some("Docs lookup".into());
        alpha.transport = Some("http".into());
        let beta = ChatMcpServerInfo::new("beta", ChatMcpServerStatus::Failed);
        let servers = vec![alpha, beta];
        let mut skills = vec![
            ChatSkillInfo { name: "deploy-helper".into(), description: Some("Ship releases".into()), scope: Some("project".into()) },
            ChatSkillInfo { name: "review".into(), description: None, scope: None },
        ];
        skills.push(ChatSkillInfo { name: "other".into(), description: Some("unrelated".into()), scope: Some("user".into()) });
        let (all_s, all_k) = filter_capabilities("  ", &servers, &skills);
        assert_eq!(all_s.len(), 2);
        assert_eq!(all_k.len(), 3);
        let (s, k) = filter_capabilities("ALPHA", &servers, &skills);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "alpha");
        assert!(k.is_empty());
        let (s, k) = filter_capabilities("http", &servers, &skills);
        assert_eq!(s.len(), 1);
        assert!(k.is_empty());
        let (s, k) = filter_capabilities("failed", &servers, &skills);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "beta");
        assert!(k.is_empty());
        let (s, k) = filter_capabilities("ship", &servers, &skills);
        assert!(s.is_empty());
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].name, "deploy-helper");
        let (_, k) = filter_capabilities("user", &servers, &skills);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].name, "other");
    }
}
