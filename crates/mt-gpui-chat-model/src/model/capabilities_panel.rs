//! Projection model for the merged "MCP servers & Skills" popover.

use super::capabilities::{skill_slash_command, ChatMcpServerInfo, ChatSkillInfo};
use super::mcp_panel::{mcp_status_word, mcp_tray_summary, McpPanelServer, McpPanelStatus, LIVE_MCP_NOTE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone { Ok, Warn, Danger, Muted }

pub fn status_tone(status: McpPanelStatus) -> StatusTone {
    match status {
        McpPanelStatus::Connected => StatusTone::Ok,
        McpPanelStatus::Pending | McpPanelStatus::NeedsAuth => StatusTone::Warn,
        McpPanelStatus::Failed => StatusTone::Danger,
        McpPanelStatus::Disabled | McpPanelStatus::NotStarted | McpPanelStatus::Unreported => StatusTone::Muted,
    }
}

pub fn status_pill(status: McpPanelStatus) -> Option<&'static str> {
    (status != McpPanelStatus::Connected).then(|| mcp_status_word(status))
}

pub fn status_sentence(status: McpPanelStatus) -> &'static str {
    match status {
        McpPanelStatus::Connected => "Connected", McpPanelStatus::Pending => "Connecting…",
        McpPanelStatus::NeedsAuth => "Needs sign-in", McpPanelStatus::Failed => "Failed",
        McpPanelStatus::Disabled => "Turned off for this session",
        McpPanelStatus::NotStarted => "Starts with the next message",
        McpPanelStatus::Unreported => "This agent reports no status for it",
    }
}

pub fn tool_count_label(count: u64) -> String {
    if count == 1 { "1 tool".into() } else { format!("{count} tools") }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpRow {
    pub name: String, pub tone: StatusTone, pub pill: Option<&'static str>, pub meta: String, pub notice: Option<String>,
}

fn clean(v: Option<&str>) -> Option<&str> { v.map(str::trim).filter(|s| !s.is_empty()) }

pub fn mcp_row(server: &McpPanelServer, reported: Option<&ChatMcpServerInfo>) -> McpRow {
    let mut parts = Vec::new();
    if let Some(c) = server.tool_count { parts.push(tool_count_label(c)); }
    for item in [
        clean(server.source.as_deref()),
        clean(reported.and_then(|r| r.transport.as_deref())),
        clean(reported.and_then(|r| r.description.as_deref())),
    ].into_iter().flatten() {
        parts.push(item.into());
    }
    let meta = if parts.is_empty() { status_sentence(server.status).into() } else { parts.join(" · ") };
    let notice = match server.status {
        McpPanelStatus::Failed => clean(server.error.as_deref()).map(str::to_string),
        McpPanelStatus::NeedsAuth => Some("Sign in to connect this server.".into()),
        _ => None,
    };
    McpRow { name: server.name.clone(), tone: status_tone(server.status), pill: status_pill(server.status), meta, notice }
}

pub fn mcp_section_badge<'a>(servers: impl IntoIterator<Item = &'a McpPanelServer>) -> String {
    let rows: Vec<McpPanelServer> = servers.into_iter().cloned().collect();
    if rows.is_empty() { return "None".into(); }
    let summary = mcp_tray_summary(&rows);
    if !summary.text.is_empty() { return summary.text; }
    if rows.len() == 1 { "1 server".into() } else { format!("{} servers", rows.len()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelEmpty { Loading, NoMatches, NoServerMatches, NeedsRefresh, NothingReported, NoServers }

impl PanelEmpty {
    pub fn text(self) -> &'static str {
        match self {
            Self::Loading => "Reading MCP status…",
            Self::NoMatches => "Nothing matches this filter.",
            Self::NoServerMatches => "No MCP servers match this filter.",
            Self::NeedsRefresh => "Refresh to query MCP status.",
            Self::NothingReported => "No MCP servers or skills reported yet.",
            Self::NoServers => "No MCP servers reported yet.",
        }
    }
}

pub fn mcp_empty_state(query: &str, panel_open: bool, loading: bool, servers: usize, skills: usize) -> Option<PanelEmpty> {
    if servers > 0 { return None; }
    if loading { return Some(PanelEmpty::Loading); }
    if !query.trim().is_empty() { return Some(if skills == 0 { PanelEmpty::NoMatches } else { PanelEmpty::NoServerMatches }); }
    if !panel_open { return Some(PanelEmpty::NeedsRefresh); }
    Some(if skills == 0 { PanelEmpty::NothingReported } else { PanelEmpty::NoServers })
}

pub fn skills_empty_text(query: &str) -> &'static str {
    if query.trim().is_empty() { "No skills reported yet." } else { "No skills match this filter." }
}

pub fn skills_section_badge(count: usize) -> String {
    if count == 0 { "None".into() } else { count.to_string() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRow { pub id: String, pub command: String, pub label: String, pub detail: Option<String> }

pub fn skill_row(agent: &str, skill: &ChatSkillInfo) -> SkillRow {
    SkillRow {
        id: format!("chat-skill-{}", skill.name),
        command: skill_slash_command(agent, &skill.name),
        label: format!("/{}", skill.name),
        detail: clean(skill.description.as_deref()).or_else(|| clean(skill.scope.as_deref())).map(str::to_string),
    }
}

pub fn note_is_live_caption(note: &str) -> bool { note == LIVE_MCP_NOTE }

pub fn filter_panel_servers<'a>(query: &str, servers: &'a [McpPanelServer]) -> Vec<&'a McpPanelServer> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() { return servers.iter().collect(); }
    let has = |s: &str| s.to_lowercase().contains(&needle);
    servers.iter().filter(|s| {
        has(&s.name) || has(mcp_status_word(s.status))
            || s.source.as_deref().is_some_and(has) || s.error.as_deref().is_some_and(has)
    }).collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::capabilities::ChatMcpServerStatus;

    fn server(name: &str, status: McpPanelStatus) -> McpPanelServer {
        McpPanelServer {
            name: name.to_string(),
            status,
            source: None,
            tool_count: None,
            error: None,
            can_sign_in: false,
            can_reconnect: false,
            can_toggle: false,
            enabled: true,
        }
    }

    #[test]
    fn tone_and_pill_follow_the_status() {
        assert_eq!(status_tone(McpPanelStatus::Connected), StatusTone::Ok);
        assert_eq!(status_tone(McpPanelStatus::Pending), StatusTone::Warn);
        assert_eq!(status_tone(McpPanelStatus::NeedsAuth), StatusTone::Warn);
        assert_eq!(status_tone(McpPanelStatus::Failed), StatusTone::Danger);
        assert_eq!(status_tone(McpPanelStatus::Disabled), StatusTone::Muted);
        assert_eq!(status_tone(McpPanelStatus::NotStarted), StatusTone::Muted);
        assert_eq!(status_tone(McpPanelStatus::Unreported), StatusTone::Muted);

        assert_eq!(status_pill(McpPanelStatus::Connected), None);
        assert_eq!(status_pill(McpPanelStatus::Pending), Some("Connecting"));
        assert_eq!(status_pill(McpPanelStatus::NeedsAuth), Some("Needs sign-in"));
        assert_eq!(status_pill(McpPanelStatus::Failed), Some("Failed"));
        assert_eq!(status_pill(McpPanelStatus::Disabled), Some("Disabled"));
        assert_eq!(status_pill(McpPanelStatus::NotStarted), Some("Not started"));
        assert_eq!(status_pill(McpPanelStatus::Unreported), Some("No status"));
    }

    #[test]
    fn row_meta_is_two_facts_and_a_healthy_row_has_no_pill() {
        let mut docs = server("docs", McpPanelStatus::Connected);
        docs.tool_count = Some(28);
        docs.source = Some("local".to_string());
        let row = mcp_row(&docs, None);
        assert_eq!(row.meta, "28 tools · local");
        assert_eq!(row.pill, None);
        assert_eq!(row.tone, StatusTone::Ok);
        assert_eq!(row.notice, None);

        let mut one = server("one", McpPanelStatus::Connected);
        one.tool_count = Some(1);
        assert_eq!(mcp_row(&one, None).meta, "1 tool");
    }

    #[test]
    fn row_falls_back_to_a_sentence_and_keeps_errors_in_the_notice() {
        let bare = mcp_row(&server("bare", McpPanelStatus::Pending), None);
        assert_eq!(bare.meta, "Connecting…");
        assert_eq!(bare.notice, None);

        let mut broken = server("broken", McpPanelStatus::Failed);
        broken.error = Some("spawn failed".to_string());
        broken.source = Some("project".to_string());
        let row = mcp_row(&broken, None);
        assert_eq!(row.meta, "project");
        assert_eq!(row.notice.as_deref(), Some("spawn failed"));
        assert_eq!(row.tone, StatusTone::Danger);

        let auth = mcp_row(&server("auth", McpPanelStatus::NeedsAuth), None);
        assert_eq!(auth.meta, "Needs sign-in");
        assert_eq!(
            auth.notice.as_deref(),
            Some("Sign in to connect this server.")
        );

        let off = mcp_row(&server("off", McpPanelStatus::Disabled), None);
        assert_eq!(off.meta, "Turned off for this session");
    }

    #[test]
    fn reported_transport_and_description_extend_the_meta_line() {
        let mut row_server = server("docs", McpPanelStatus::Connected);
        row_server.tool_count = Some(2);
        let mut reported = ChatMcpServerInfo::new("docs", ChatMcpServerStatus::Connected);
        reported.transport = Some("http".to_string());
        reported.description = Some("Documentation server".to_string());
        let row = mcp_row(&row_server, Some(&reported));
        assert_eq!(row.meta, "2 tools · http · Documentation server");

        // Blank fields never add an empty ` · ` segment.
        let mut blank = ChatMcpServerInfo::new("docs", ChatMcpServerStatus::Connected);
        blank.transport = Some("  ".to_string());
        blank.description = Some(String::new());
        assert_eq!(mcp_row(&row_server, Some(&blank)).meta, "2 tools");
    }

    #[test]
    fn section_badge_counts_what_needs_attention() {
        assert_eq!(mcp_section_badge(&[]), "None");
        assert_eq!(
            mcp_section_badge(&[
                server("a", McpPanelStatus::Connected),
                server("b", McpPanelStatus::Connected),
            ]),
            "2 connected"
        );
        assert_eq!(
            mcp_section_badge(&[
                server("a", McpPanelStatus::Connected),
                server("b", McpPanelStatus::NeedsAuth),
                server("c", McpPanelStatus::Failed),
            ]),
            "1 connected · 1 need sign-in · 1 failed"
        );
        // Nothing to announce: still say how many rows there are.
        assert_eq!(
            mcp_section_badge(&[server("a", McpPanelStatus::Disabled)]),
            "1 server"
        );
        assert_eq!(
            mcp_section_badge(&[
                server("a", McpPanelStatus::Disabled),
                server("b", McpPanelStatus::Unreported),
            ]),
            "2 servers"
        );
        // Works on a filtered view too.
        let rows = vec![
            server("alpha", McpPanelStatus::Connected),
            server("beta", McpPanelStatus::Failed),
        ];
        let visible = filter_panel_servers("alpha", &rows);
        assert_eq!(mcp_section_badge(visible), "1 connected");
    }

    #[test]
    fn empty_states_cover_filter_refresh_and_nothing_reported() {
        assert_eq!(mcp_empty_state("", true, false, 1, 0), None);
        assert_eq!(
            mcp_empty_state("zzz", true, false, 0, 0),
            Some(PanelEmpty::NoMatches)
        );
        assert_eq!(
            mcp_empty_state("zzz", true, false, 0, 2),
            Some(PanelEmpty::NoServerMatches)
        );
        assert_eq!(
            mcp_empty_state("  ", false, false, 0, 0),
            Some(PanelEmpty::NeedsRefresh)
        );
        assert_eq!(
            mcp_empty_state("", true, false, 0, 0),
            Some(PanelEmpty::NothingReported)
        );
        assert_eq!(
            mcp_empty_state("", true, false, 0, 3),
            Some(PanelEmpty::NoServers)
        );
        // A read in flight hides every other reason, filter included.
        assert_eq!(
            mcp_empty_state("zzz", true, true, 0, 0),
            Some(PanelEmpty::Loading)
        );
        assert_eq!(PanelEmpty::Loading.text(), "Reading MCP status…");
        assert_eq!(PanelEmpty::NoMatches.text(), "Nothing matches this filter.");
        assert_eq!(
            PanelEmpty::NoServerMatches.text(),
            "No MCP servers match this filter."
        );
        assert_eq!(
            PanelEmpty::NeedsRefresh.text(),
            "Refresh to query MCP status."
        );
    }

    #[test]
    fn skill_rows_keep_the_command_and_ellipsizable_detail() {
        let skill = ChatSkillInfo {
            name: "code-simplifier".into(),
            description: Some("Simplify the current diff".into()),
            scope: Some("user".into()),
        };
        let row = skill_row("claude", &skill);
        assert_eq!(row.id, "chat-skill-code-simplifier");
        assert_eq!(row.label, "/code-simplifier");
        assert_eq!(row.command, "/code-simplifier ");
        assert_eq!(row.detail.as_deref(), Some("Simplify the current diff"));

        let pi = skill_row("pi", &skill);
        assert_eq!(pi.command, "/skill:code-simplifier ");

        let bare = ChatSkillInfo {
            name: "review".into(),
            description: None,
            scope: None,
        };
        assert_eq!(skill_row("claude", &bare).detail, None);

        let scoped = ChatSkillInfo {
            name: "review".into(),
            description: Some("   ".into()),
            scope: Some("project".into()),
        };
        assert_eq!(skill_row("claude", &scoped).detail.as_deref(), Some("project"));

        assert_eq!(skills_section_badge(0), "None");
        assert_eq!(skills_section_badge(3), "3");
        assert_eq!(skills_empty_text(""), "No skills reported yet.");
        assert_eq!(skills_empty_text("x"), "No skills match this filter.");
    }

    #[test]
    fn live_caption_is_recognized_and_filters_match_source_too() {
        assert!(note_is_live_caption(LIVE_MCP_NOTE));
        assert!(!note_is_live_caption("pi lists its MCP servers once"));

        let mut docs = server("docs", McpPanelStatus::Connected);
        docs.source = Some("project".to_string());
        let mut browser = server("browser", McpPanelStatus::Failed);
        browser.error = Some("spawn failed".to_string());
        let rows = vec![docs, browser];
        let names = |query: &str| {
            filter_panel_servers(query, &rows)
                .iter()
                .map(|row| row.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(""), vec!["docs", "browser"]);
        assert_eq!(names("  "), vec!["docs", "browser"]);
        assert_eq!(names("DOC"), vec!["docs"]);
        assert_eq!(names("failed"), vec!["browser"]);
        assert_eq!(names("spawn"), vec!["browser"]);
        assert_eq!(names("project"), vec!["docs"]);
        assert!(names("nothing").is_empty());
    }
}
