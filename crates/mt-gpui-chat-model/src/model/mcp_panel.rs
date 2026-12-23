//! `/mcp` panel model, row normalization, and pure state machine.

use serde_json::Value;

use super::capabilities::{ChatMcpServerInfo, ChatMcpServerStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum McpPanelStatus { Connected, Pending, NeedsAuth, Failed, Disabled, NotStarted, Unreported }

impl McpPanelStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected", Self::Pending => "pending", Self::NeedsAuth => "needs-auth",
            Self::Failed => "failed", Self::Disabled => "disabled", Self::NotStarted => "not-started",
            Self::Unreported => "unreported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPanelServer {
    pub name: String,
    pub status: McpPanelStatus,
    pub source: Option<String>,
    pub tool_count: Option<u64>,
    pub error: Option<String>,
    pub can_sign_in: bool,
    pub can_reconnect: bool,
    pub can_toggle: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInFinish { Callback, External }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpSignIn { pub server: String, pub url: String, pub finish: SignInFinish }

fn trim_val(v: Option<&Value>) -> String { v.and_then(Value::as_str).map(str::trim).unwrap_or("").into() }

pub fn mcp_failure_message(error: Option<&str>) -> Option<String> {
    let line = error.unwrap_or("").split('\n').next().unwrap_or("").trim();
    (!line.is_empty()).then(|| line.chars().take(300).collect())
}

pub fn mcp_web_url(url: &str) -> Option<String> {
    let t = url.trim();
    if t.is_empty() || t.chars().any(|c| c.is_control() || c.is_whitespace()) { return None; }
    let rest = t.strip_prefix("https://").or_else(|| t.strip_prefix("http://"))?;
    (!rest.is_empty()).then(|| t.into())
}

fn panel_status(raw: &str) -> McpPanelStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "connected" => McpPanelStatus::Connected,
        "pending" | "connecting" | "starting" => McpPanelStatus::Pending,
        "needs-auth" | "needs_auth" | "auth_required" => McpPanelStatus::NeedsAuth,
        "failed" | "error" | "disconnected" => McpPanelStatus::Failed,
        "disabled" => McpPanelStatus::Disabled,
        _ => McpPanelStatus::Unreported,
    }
}

pub fn parse_mcp_status_rows(raw: &Value) -> Vec<McpPanelServer> {
    let rows = raw.as_array()
        .or_else(|| raw.as_object().and_then(|o| o.get("mcpServers")).and_then(Value::as_array));
    let Some(rows) = rows else { return Vec::new(); };
    rows.iter().filter_map(|item| {
        let o = item.as_object()?;
        let name = trim_val(o.get("name"));
        if name.is_empty() { return None; }
        let status = panel_status(&trim_val(o.get("status")));
        let transport = o.get("config").and_then(Value::as_object).map(|c| trim_val(c.get("type"))).unwrap_or_default();
        let tools = o.get("tools").and_then(Value::as_array).map(|l| l.len() as u64);
        let source = ["source", "scope"].iter().map(|k| trim_val(o.get(*k))).find(|s| !s.is_empty());
        let enabled = status != McpPanelStatus::Disabled;
        Some(McpPanelServer {
            name, status, source,
            tool_count: (status == McpPanelStatus::Connected).then_some(tools).flatten(),
            error: (status == McpPanelStatus::Failed).then(|| mcp_failure_message(o.get("error").and_then(Value::as_str))).flatten(),
            can_sign_in: matches!(transport.as_str(), "http" | "sse" | "claudeai-proxy") && enabled,
            can_reconnect: enabled,
            can_toggle: true,
            enabled,
        })
    }).collect()
}

pub fn degraded_mcp_servers(list: &[ChatMcpServerInfo], running: bool) -> Vec<McpPanelServer> {
    list.iter().map(|s| {
        let status = match s.status {
            ChatMcpServerStatus::Connected => McpPanelStatus::Connected,
            ChatMcpServerStatus::Starting => McpPanelStatus::Pending,
            ChatMcpServerStatus::AuthRequired => McpPanelStatus::NeedsAuth,
            ChatMcpServerStatus::Failed => McpPanelStatus::Failed,
            ChatMcpServerStatus::Configured if !running => McpPanelStatus::NotStarted,
            ChatMcpServerStatus::Configured | ChatMcpServerStatus::Unknown => McpPanelStatus::Unreported,
        };
        McpPanelServer {
            name: s.name.clone(), status, source: s.scope.clone(),
            tool_count: (status == McpPanelStatus::Connected).then_some(s.tool_count).flatten(),
            error: (status == McpPanelStatus::Failed).then(|| mcp_failure_message(s.error.as_deref())).flatten(),
            can_sign_in: false, can_reconnect: false, can_toggle: false, enabled: true,
        }
    }).collect()
}

pub fn mcp_status_word(status: McpPanelStatus) -> &'static str {
    match status {
        McpPanelStatus::Connected => "Connected", McpPanelStatus::Pending => "Connecting",
        McpPanelStatus::NeedsAuth => "Needs sign-in", McpPanelStatus::Failed => "Failed",
        McpPanelStatus::Disabled => "Disabled", McpPanelStatus::NotStarted => "Not started",
        McpPanelStatus::Unreported => "No status",
    }
}

pub fn mcp_server_line(s: &McpPanelServer) -> String {
    match s.status {
        McpPanelStatus::Connected => match s.tool_count {
            None => "Connected".into(), Some(1) => "1 tool".into(), Some(n) => format!("{n} tools"),
        },
        McpPanelStatus::Pending => "Connecting…".into(),
        McpPanelStatus::NeedsAuth => "Needs sign-in".into(),
        McpPanelStatus::Failed => s.error.as_deref().map_or_else(|| "Failed".into(), |e| format!("Failed: {e}")),
        McpPanelStatus::Disabled => "Turned off for this session".into(),
        McpPanelStatus::NotStarted => "Starts with the next message".into(),
        McpPanelStatus::Unreported => "This agent reports no status for it".into(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTraySummary { pub connected: usize, pub needs_auth: usize, pub failed: usize, pub text: String }

pub fn mcp_tray_summary(servers: &[McpPanelServer]) -> McpTraySummary {
    let (mut connected, mut needs_auth, mut failed) = (0, 0, 0);
    for s in servers {
        match s.status {
            McpPanelStatus::Connected => connected += 1,
            McpPanelStatus::NeedsAuth => needs_auth += 1,
            McpPanelStatus::Failed => failed += 1,
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if connected > 0 { parts.push(format!("{connected} connected")); }
    if needs_auth > 0 { parts.push(format!("{needs_auth} need sign-in")); }
    if failed > 0 { parts.push(format!("{failed} failed")); }
    McpTraySummary { connected, needs_auth, failed, text: parts.join(" · ") }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpSourceKind { Live, Reported, Configured }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpAction { SignIn { server: String }, Reconnect { server: String }, Toggle { server: String, enabled: bool } }

impl McpAction {
    pub fn server(&self) -> &str {
        match self { Self::SignIn { server } | Self::Reconnect { server } | Self::Toggle { server, .. } => server }
    }
}

pub fn sign_in_from_answer(server: &str, answer: &Value) -> Option<McpSignIn> {
    let url = mcp_web_url(answer.get("authUrl").and_then(Value::as_str)?)?;
    let finish = if answer.get("callbackExpected").and_then(Value::as_bool) == Some(true) { SignInFinish::Callback } else { SignInFinish::External };
    Some(McpSignIn { server: server.into(), url, finish })
}

pub fn degraded_note(agent: &str, running: bool, fallback_reason: &str) -> String {
    if !running {
        let name = match agent { "claude" => "Claude", "codex" => "Codex", _ => "pi" };
        return format!("No {name} session is running in this tab; these are the servers a session here would start with.");
    }
    match agent {
        "claude" if fallback_reason.is_empty() => "This Claude session cannot report live status; showing what was configured and what it reported when it connected.",
        "claude" => "Live status is unavailable right now; showing what was configured and what this session reported when it connected.",
        "codex" => "Codex pushes MCP status changes to this tab; these rows are its latest report. Signing in and switching servers are Claude-only.",
        _ => "pi lists its MCP servers once, when the session connects; it has no live status, no sign-in and no per-session switch.",
    }.into()
}

pub const LIVE_MCP_NOTE: &str = "Live status from this Claude session.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpPanelState {
    pub open: bool,
    pub source: McpSourceKind,
    pub note: String,
    pub servers: Vec<McpPanelServer>,
    pub sign_in: Option<McpSignIn>,
    pub busy: Option<McpAction>,
    pub loading: bool,
    pub error: String,
    pub fallback_reason: String,
    pub used_fallback: bool,
    pub cycle: u64,
}

impl Default for McpPanelState {
    fn default() -> Self {
        Self {
            open: false, source: McpSourceKind::Configured, note: String::new(), servers: Vec::new(),
            sign_in: None, busy: None, loading: false, error: String::new(),
            fallback_reason: String::new(), used_fallback: false, cycle: 0,
        }
    }
}

impl McpPanelState {
    pub fn new() -> Self { Self::default() }

    fn reset_open(&mut self, source: McpSourceKind, note: String, servers: Vec<McpPanelServer>, loading: bool) {
        self.open = true; self.source = source; self.note = note; self.servers = servers;
        self.sign_in = None; self.busy = None; self.error.clear(); self.fallback_reason.clear();
        self.used_fallback = false; self.cycle += 1; self.loading = loading;
    }

    pub fn open_live(&mut self) { self.reset_open(McpSourceKind::Live, LIVE_MCP_NOTE.into(), Vec::new(), true); }
    pub fn open_degraded(&mut self, kind: McpSourceKind, note: impl Into<String>, servers: Vec<McpPanelServer>) {
        self.reset_open(kind, note.into(), servers, false);
    }
    pub fn close(&mut self) {
        if !self.open { return; }
        self.open = false; self.cycle += 1; self.sign_in = None; self.busy = None; self.loading = false;
    }
    pub fn back(&mut self) -> bool { if !self.open { return false; } self.close(); true }
    pub fn begin_refresh(&mut self) -> Option<(u64, McpSourceKind)> {
        if !self.open { return None; }
        self.loading = true;
        Some((self.cycle, self.source))
    }
    pub fn apply_live_list(&mut self, cycle: u64, raw: &Value) -> bool {
        if cycle != self.cycle || !self.open { return false; }
        let readable = raw.is_array() || raw.as_object().and_then(|o| o.get("mcpServers")).is_some_and(Value::is_array);
        if !readable { return self.fail_live_read(cycle, "Claude answered the status request with something this panel cannot read"); }
        self.accept_servers(parse_mcp_status_rows(raw));
        true
    }
    pub fn fail_live_read(&mut self, cycle: u64, reason: &str) -> bool {
        if cycle != self.cycle || !self.open { return false; }
        self.loading = false;
        if self.used_fallback { self.error = reason.into(); return true; }
        self.used_fallback = true; self.fallback_reason = reason.into();
        self.source = McpSourceKind::Reported; self.error.clear();
        true
    }
    pub fn apply_fallback(&mut self, cycle: u64, servers: Vec<McpPanelServer>) -> bool {
        if cycle != self.cycle || !self.open { return false; }
        self.accept_servers(servers);
        true
    }
    fn accept_servers(&mut self, servers: Vec<McpPanelServer>) {
        self.servers = servers; self.loading = false; self.error.clear();
        if self.sign_in.as_ref().is_some_and(|si| self.servers.iter().any(|s| s.name == si.server && s.status == McpPanelStatus::Connected)) {
            self.sign_in = None;
        }
    }
    pub fn begin_action(&mut self, action: McpAction) -> bool {
        if !self.open || self.busy.is_some() { return false; }
        self.busy = Some(action); self.error.clear(); true
    }
    pub fn finish_sign_in(&mut self, server: &str, answer: &Value) -> Option<McpSignIn> {
        let sign_in = sign_in_from_answer(server, answer);
        if sign_in.is_some() { self.sign_in = sign_in.clone(); }
        else { self.error = "This server cannot be signed in to from here.".into(); }
        self.busy = None;
        sign_in
    }
    pub fn finish_action(&mut self, error: Option<&str>) {
        if matches!(self.busy, Some(McpAction::Reconnect { .. })) { self.sign_in = None; }
        if let Some(err) = error { self.error = err.into(); }
        self.busy = None;
    }
    pub fn summary_text(&self) -> String {
        if self.loading { return "Loading…".into(); }
        if self.servers.is_empty() { return if self.error.is_empty() { "None set up for this chat".into() } else { String::new() }; }
        mcp_tray_summary(&self.servers).text
    }
    pub fn row_actions(&self, server: &McpPanelServer) -> Vec<RowAction> {
        if let Some(si) = self.sign_in.as_ref().filter(|s| s.server == server.name) {
            return vec![
                match si.finish { SignInFinish::External => RowAction::Done, SignInFinish::Callback => RowAction::OpenAgain },
                RowAction::CancelSignIn,
            ];
        }
        if self.source == McpSourceKind::Live {
            if server.can_sign_in && server.status == McpPanelStatus::NeedsAuth { return vec![RowAction::SignIn]; }
            if server.can_reconnect && server.status == McpPanelStatus::Failed { return vec![RowAction::Reconnect]; }
        }
        Vec::new()
    }
    pub fn can_toggle(&self) -> bool { self.source == McpSourceKind::Live && self.sign_in.is_none() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction { SignIn, Reconnect, Done, OpenAgain, CancelSignIn }
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_rows_normalize_actions_and_hide_config_secrets() {
        let raw = json!([
            {
                "name": "docs",
                "status": "connected",
                "source": "project",
                "config": {"type": "http", "url": "https://secret", "headers": {"Authorization": "x"}},
                "tools": [1, 2, 3]
            },
            {
                "name": "local",
                "status": "failed",
                "error": "boom\nsecond line",
                "config": {"type": "stdio"}
            },
            {
                "name": "off",
                "status": "disabled",
                "config": {"type": "http"}
            },
            {
                "name": "weird",
                "status": "something-new"
            }
        ]);
        let rows = parse_mcp_status_rows(&raw);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].status, McpPanelStatus::Connected);
        assert_eq!(rows[0].tool_count, Some(3));
        assert_eq!(rows[0].source.as_deref(), Some("project"));
        assert!(rows[0].can_sign_in);
        assert!(rows[0].can_toggle);
        assert_eq!(rows[1].tool_count, None);
        assert_eq!(rows[1].error.as_deref(), Some("boom"));
        assert!(!rows[1].can_sign_in);
        assert!(rows[1].can_reconnect);
        assert_eq!(rows[2].status, McpPanelStatus::Disabled);
        assert!(!rows[2].can_sign_in && !rows[2].can_reconnect);
        assert_eq!(rows[3].status, McpPanelStatus::Unreported);
        // Reading a wrapped object works too.
        let wrapped = parse_mcp_status_rows(&json!({"mcpServers": [{"name": "x", "status": "pending"}]}));
        assert_eq!(wrapped[0].status, McpPanelStatus::Pending);
        assert!(parse_mcp_status_rows(&json!("nope")).is_empty());
    }

    #[test]
    fn degraded_rows_distinguish_not_started_and_unreported() {
        let list = vec![
            ChatMcpServerInfo::new("c", ChatMcpServerStatus::Configured),
            ChatMcpServerInfo::new("f", ChatMcpServerStatus::Failed),
            ChatMcpServerInfo {
                tool_count: Some(2),
                error: Some("e".into()),
                ..ChatMcpServerInfo::new("ok", ChatMcpServerStatus::Connected)
            },
        ];
        let stopped = degraded_mcp_servers(&list, false);
        assert_eq!(stopped[0].status, McpPanelStatus::NotStarted);
        assert_eq!(stopped[2].tool_count, Some(2));
        assert!(!stopped[1].can_reconnect && !stopped[1].can_toggle);
        let running = degraded_mcp_servers(&list, true);
        assert_eq!(running[0].status, McpPanelStatus::Unreported);
        let failed = degraded_mcp_servers(&[ChatMcpServerInfo {
            error: Some("bad".into()),
            ..ChatMcpServerInfo::new("f", ChatMcpServerStatus::Failed)
        }], true);
        assert_eq!(failed[0].status, McpPanelStatus::Failed);
        assert_eq!(failed[0].error.as_deref(), Some("bad"));
    }

    #[test]
    fn words_lines_and_tray_summary() {
        let mut server = McpPanelServer {
            name: "a".into(),
            status: McpPanelStatus::Connected,
            source: None,
            tool_count: Some(1),
            error: None,
            can_sign_in: false,
            can_reconnect: false,
            can_toggle: false,
            enabled: true,
        };
        assert_eq!(mcp_status_word(McpPanelStatus::NeedsAuth), "Needs sign-in");
        assert_eq!(mcp_server_line(&server), "1 tool");
        server.tool_count = Some(4);
        assert_eq!(mcp_server_line(&server), "4 tools");
        server.status = McpPanelStatus::Failed;
        server.error = Some("oops".into());
        assert_eq!(mcp_server_line(&server), "Failed: oops");
        server.error = None;
        assert_eq!(mcp_server_line(&server), "Failed");
        server.status = McpPanelStatus::Unreported;
        assert_eq!(mcp_server_line(&server), "This agent reports no status for it");
        assert_eq!(mcp_status_word(McpPanelStatus::NotStarted), "Not started");

        let summary = mcp_tray_summary(&[
            server.clone(),
            McpPanelServer { status: McpPanelStatus::Connected, ..server.clone() },
            McpPanelServer { status: McpPanelStatus::NeedsAuth, name: "b".into(), ..server.clone() },
            McpPanelServer { status: McpPanelStatus::Failed, name: "c".into(), ..server },
        ]);
        assert_eq!(summary.connected, 1);
        assert_eq!(summary.needs_auth, 1);
        assert_eq!(summary.failed, 1);
        assert_eq!(summary.text, "1 connected · 1 need sign-in · 1 failed");
    }

    #[test]
    fn web_urls_and_sign_in_answers_are_sanitized() {
        assert_eq!(mcp_web_url("https://example.com/auth"), Some("https://example.com/auth".to_string()));
        assert_eq!(mcp_web_url("http://localhost:3000/x"), Some("http://localhost:3000/x".to_string()));
        assert_eq!(mcp_web_url("javascript:alert(1)"), None);
        assert_eq!(mcp_web_url("file:///etc/passwd"), None);
        assert_eq!(mcp_web_url("https://example.com/a b"), None);
        assert_eq!(mcp_web_url(""), None);

        let answer = json!({"authUrl": "https://login.example.com", "callbackExpected": true});
        let sign_in = sign_in_from_answer("docs", &answer).unwrap();
        assert_eq!(sign_in.finish, SignInFinish::Callback);
        assert_eq!(sign_in.server, "docs");
        assert_eq!(sign_in.url, "https://login.example.com");
        let external = sign_in_from_answer("docs", &json!({"authUrl": "https://x.test"})).unwrap();
        assert_eq!(external.finish, SignInFinish::External);
        assert!(sign_in_from_answer("docs", &json!({"authUrl": "javascript:1"})).is_none());
        assert_eq!(mcp_failure_message(Some(" a\nb")), Some("a".to_string()));
        assert_eq!(mcp_failure_message(Some("  ")), None);
        assert_eq!(mcp_failure_message(None), None);
    }

    #[test]
    fn panel_state_machine_handles_open_stale_reads_and_fallback() {
        let mut panel = McpPanelState::new();
        panel.open_live();
        let (cycle, kind) = panel.begin_refresh().unwrap();
        assert_eq!(kind, McpSourceKind::Live);
        assert!(panel.summary_text() == "Loading…");
        assert!(panel.apply_live_list(cycle, &json!({"mcpServers": [{"name": "a", "status": "connected"}]})));
        assert_eq!(panel.servers.len(), 1);
        assert_eq!(panel.summary_text(), "1 connected");
        assert!(!panel.apply_live_list(cycle + 1, &json!([])));

        // A failed live read falls back once; a second failure reports the error.
        panel.open_live();
        let (cycle, _) = panel.begin_refresh().unwrap();
        assert!(panel.fail_live_read(cycle, "timed out"));
        assert!(panel.used_fallback);
        assert_eq!(panel.source, McpSourceKind::Reported);
        assert_eq!(panel.fallback_reason, "timed out");
        assert!(panel.apply_fallback(cycle, degraded_mcp_servers(&[], false)));
        let (cycle2, _) = panel.begin_refresh().unwrap();
        assert!(panel.fail_live_read(cycle2, "still broken"));
        assert_eq!(panel.error, "still broken");
        assert!(!panel.apply_live_list(cycle.saturating_sub(1), &json!({"mcpServers": []})));
        assert!(panel.back());
        assert!(!panel.open);
        assert!(!panel.back());
    }

    #[test]
    fn panel_actions_sign_in_and_row_buttons() {
        let mut row = McpPanelServer {
            name: "docs".into(),
            status: McpPanelStatus::NeedsAuth,
            source: None,
            tool_count: None,
            error: None,
            can_sign_in: true,
            can_reconnect: true,
            can_toggle: true,
            enabled: true,
        };
        let mut panel = McpPanelState::new();
        panel.open_live();
        let (cycle, _) = panel.begin_refresh().unwrap();
        panel.apply_live_list(cycle, &json!({"mcpServers": []}));
        panel.servers = vec![row.clone()];
        assert_eq!(panel.row_actions(&row), vec![RowAction::SignIn]);
        assert!(panel.begin_action(McpAction::SignIn { server: "docs".into() }));
        assert!(!panel.begin_action(McpAction::Reconnect { server: "docs".into() }));
        let answer = json!({"authUrl": "https://login.test", "callbackExpected": true});
        let sign_in = panel.finish_sign_in("docs", &answer).unwrap();
        assert_eq!(sign_in.url, "https://login.test");
        assert_eq!(panel.row_actions(&row), vec![RowAction::OpenAgain, RowAction::CancelSignIn]);
        panel.sign_in = Some(McpSignIn {
            server: "docs".into(),
            url: "https://login.test".into(),
            finish: SignInFinish::External,
        });
        assert_eq!(panel.row_actions(&row), vec![RowAction::Done, RowAction::CancelSignIn]);
        assert!(!panel.can_toggle());
        // Connected row clears a pending sign-in on the next read.
        panel.sign_in = Some(McpSignIn {
            server: "docs".into(),
            url: "https://login.test".into(),
            finish: SignInFinish::Callback,
        });
        let (cycle, _) = panel.begin_refresh().unwrap();
        panel.apply_live_list(cycle, &json!({"mcpServers": [{"name": "docs", "status": "connected"}]}));
        assert!(panel.sign_in.is_none());
        row.status = McpPanelStatus::Failed;
        row.can_sign_in = false;
        assert_eq!(panel.row_actions(&row), vec![RowAction::Reconnect]);
        row.status = McpPanelStatus::NeedsAuth;
        assert_eq!(panel.row_actions(&row), vec![]);
        // Degraded sources never offer actions.
        panel.open_degraded(McpSourceKind::Reported, degraded_note("claude", true, ""), vec![row.clone()]);
        assert_eq!(panel.row_actions(&row), vec![]);
        assert!(!panel.can_toggle());
        assert!(!degraded_note("pi", true, "").contains("mcp_servers"));
        assert!(degraded_note("pi", true, "").contains("pi lists its MCP servers"));
        assert!(degraded_note("codex", false, "").starts_with("No Codex session is running"));
    }
}
