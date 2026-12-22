//! Ported from `tests/test-chat-capabilities.ts`.

use serde_json::json;

use crate::model::capabilities::{
    apply_codex_mcp_status_update, extract_mcp_from_tools, format_capability_summary,
    merge_mcp_servers, merge_skills, parse_claude_mcp_servers, parse_codex_mcp_servers,
    parse_pi_mcp_section, skill_slash_command, ChatCapabilities, ChatMcpServerInfo,
    ChatMcpServerStatus, ChatSkillInfo,
};

fn names(servers: &[ChatMcpServerInfo]) -> Vec<&str> {
    servers.iter().map(|s| s.name.as_str()).collect()
}

fn server<'a>(servers: &'a [ChatMcpServerInfo], name: &str) -> &'a ChatMcpServerInfo {
    servers
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no server named {name} in {:?}", names(servers)))
}

#[test]
fn pi_mcp_section_parsing_matches_oracle() {
    let pi_section = [
        "MCP servers whose tools are not declared to you. Call the tools of `codemode` servers from codemode scripts.",
        "- mcp__vs_debug (codemode): Visual Studio 调试信息：调用栈、局部变量、线程、内存、表达式求值、输出窗口",
        "- mcp__github (tool_search): GitHub issues and pull requests",
        "- … 2 more servers; find their tools with searchTools()",
    ]
    .join("\n");

    let parsed = parse_pi_mcp_section(&pi_section);
    assert_eq!(parsed.len(), 2, "{:?}", names(&parsed));
    assert!(parsed.iter().all(|e| !e.name.starts_with("mcp__")));
    let vs = parsed
        .iter()
        .find(|e| e.name == "vs_debug" || e.name == "vs-debug")
        .expect("vs_debug entry");
    assert_eq!(
        vs.description.as_deref(),
        Some("Visual Studio 调试信息：调用栈、局部变量、线程、内存、表达式求值、输出窗口")
    );
    assert!(parsed
        .iter()
        .all(|e| e.status == ChatMcpServerStatus::Connected));
    assert!(!parsed
        .iter()
        .any(|e| e.name.contains('…') || e.name.contains("more")));

    let plain = parse_pi_mcp_section("- github: GitHub issues\n- linear (direct)");
    assert_eq!(plain.len(), 2, "{:?}", names(&plain));
    assert_eq!(names(&plain), vec!["github", "linear"]);
    assert_eq!(plain[0].description.as_deref(), Some("GitHub issues"));
    assert_eq!(plain[1].description, None);

    assert!(parse_pi_mcp_section("").is_empty());
    assert!(parse_pi_mcp_section("\n  \n\t\n").is_empty());
    assert!(
        parse_pi_mcp_section("MCP servers whose tools are not declared to you.").is_empty()
    );
    assert!(parse_pi_mcp_section("- \n- (codemode): orphan summary").is_empty());
}

#[test]
fn pi_tool_declarations_extract_mcp_servers_and_counts() {
    let tools = vec![
        json!({ "name": "mcp__vs_debug__get_callstack" }),
        json!({ "name": "mcp__vs_debug__evaluate" }),
        json!({ "name": "mcp__github__create_issue" }),
        json!({ "name": "bash" }),
        json!({ "name": "mcp__broken" }),
        json!({ "name": "" }),
        json!({ "name": 42 }),
        json!(null),
        json!("mcp__string__tool"),
    ];
    let extracted = extract_mcp_from_tools(&tools);
    assert_eq!(extracted.len(), 2, "{:?}", names(&extracted));
    for entry in &extracted {
        let expected = if entry.name.contains("vs") { 2 } else { 1 };
        assert_eq!(entry.tool_count, Some(expected), "{entry:?}");
        assert_eq!(entry.status, ChatMcpServerStatus::Connected);
        assert!(!entry.name.contains("get_callstack") && !entry.name.contains("__"));
    }
    assert!(!names(&extracted).iter().any(|n| *n == "broken" || n.is_empty()));

    assert!(extract_mcp_from_tools(&[]).is_empty());
}

#[test]
fn claude_system_init_mcp_servers_and_aliases() {
    let parsed = parse_claude_mcp_servers(&json!([
        { "name": "github", "status": "connected" },
        { "name": "sentry", "status": "pending" },
        { "name": "linear", "status": "needs-auth" },
        { "name": "jira", "status": "failed", "error": "spawn ENOENT" },
        { "name": "figma", "status": "disabled" },
        { "name": "" },
        { "status": "connected" },
        "bare-name",
        42,
        null
    ]));
    assert_eq!(
        &names(&parsed)[..4],
        &["github", "sentry", "linear", "jira"]
    );
    assert_eq!(
        server(&parsed, "github").status,
        ChatMcpServerStatus::Connected
    );
    assert_eq!(
        server(&parsed, "sentry").status,
        ChatMcpServerStatus::Starting
    );
    assert_eq!(
        server(&parsed, "linear").status,
        ChatMcpServerStatus::AuthRequired
    );
    assert_eq!(
        server(&parsed, "jira").error.as_deref(),
        Some("spawn ENOENT")
    );
    assert!(!names(&parsed).contains(&"figma"));
    assert!(parsed.iter().all(|e| !e.name.trim().is_empty()));
    assert_eq!(
        server(&parsed, "bare-name").status,
        ChatMcpServerStatus::Unknown
    );
    assert_eq!(parsed.len(), 5, "{:?}", names(&parsed));

    let aliases = parse_claude_mcp_servers(&json!([
        { "name": "a", "status": "connecting" },
        { "name": "b", "status": "auth_required" },
        { "name": "c", "status": "error" },
        { "name": "d", "status": "disconnected" },
        { "name": "e", "status": "something-new" },
        { "name": "f" }
    ]));
    assert_eq!(server(&aliases, "a").status, ChatMcpServerStatus::Starting);
    assert_eq!(
        server(&aliases, "b").status,
        ChatMcpServerStatus::AuthRequired
    );
    assert_eq!(server(&aliases, "c").status, ChatMcpServerStatus::Failed);
    assert_eq!(server(&aliases, "d").status, ChatMcpServerStatus::Failed);
    assert_eq!(server(&aliases, "e").status, ChatMcpServerStatus::Unknown);
    assert_eq!(server(&aliases, "f").status, ChatMcpServerStatus::Unknown);

    assert!(parse_claude_mcp_servers(&json!(null)).is_empty());
    assert!(parse_claude_mcp_servers(&json!("github")).is_empty());
    assert!(parse_claude_mcp_servers(&json!([])).is_empty());
}

#[test]
fn codex_paginated_mcp_status_list_and_live_updates() {
    let codex_page = json!({
        "data": [
            {
                "name": "github",
                "runtimeStatus": "connected",
                "tools": { "create_issue": { "name": "create_issue" }, "list_issues": { "name": "list_issues" } },
                "toolsError": null,
                "authStatus": "oAuth"
            },
            { "name": "sentry", "runtimeStatus": "starting", "tools": {}, "toolsError": null, "authStatus": "unknown" },
            { "name": "linear", "runtimeStatus": "authenticationRequired", "tools": {}, "toolsError": null, "authStatus": "notLoggedIn" },
            { "name": "jira", "runtimeStatus": "failed", "tools": {}, "toolsError": "spawn ENOENT", "authStatus": "unknown" },
            { "name": "idle", "runtimeStatus": "notStarted", "tools": {}, "toolsError": null, "authStatus": "unknown" },
            { "name": "off", "runtimeStatus": "disabled", "tools": {}, "toolsError": null, "authStatus": "unknown" },
            { "name": "gone", "runtimeStatus": "cancelled", "tools": {}, "toolsError": null, "authStatus": "unknown" },
            { "name": "quiet", "runtimeStatus": null, "tools": {}, "toolsError": null, "authStatus": "unknown" }
        ],
        "nextCursor": null
    });

    let parsed = parse_codex_mcp_servers(&codex_page);
    assert_eq!(
        server(&parsed, "github").status,
        ChatMcpServerStatus::Connected
    );
    assert_eq!(
        server(&parsed, "sentry").status,
        ChatMcpServerStatus::Starting
    );
    assert_eq!(
        server(&parsed, "linear").status,
        ChatMcpServerStatus::AuthRequired
    );
    assert_eq!(server(&parsed, "jira").status, ChatMcpServerStatus::Failed);
    assert_eq!(
        server(&parsed, "idle").status,
        ChatMcpServerStatus::Configured
    );
    assert_eq!(server(&parsed, "github").tool_count, Some(2));
    assert_eq!(server(&parsed, "sentry").tool_count, Some(0));
    assert_eq!(
        server(&parsed, "jira").error.as_deref(),
        Some("spawn ENOENT")
    );
    assert!(!names(&parsed).contains(&"off"));
    assert!(!names(&parsed).contains(&"gone"));
    assert!(matches!(
        server(&parsed, "quiet").status,
        ChatMcpServerStatus::Configured | ChatMcpServerStatus::Unknown
    ));
    assert_eq!(parsed.len(), 6, "{:?}", names(&parsed));

    // Bare array, null, error, junk, ready spelling.
    assert_eq!(parse_codex_mcp_servers(&codex_page["data"]).len(), 6);
    assert!(parse_codex_mcp_servers(&json!(null)).is_empty());
    assert!(parse_codex_mcp_servers(&json!({ "data": null })).is_empty());
    assert!(
        parse_codex_mcp_servers(&json!({ "data": [null, 7, { "status": "connected" }] }))
            .is_empty()
    );
    let ready_list =
        parse_codex_mcp_servers(&json!({ "data": [{ "name": "r", "runtimeStatus": "ready" }] }));
    assert_eq!(
        server(&ready_list, "r").status,
        ChatMcpServerStatus::Connected
    );

    // Live updates.
    let mut gh = ChatMcpServerInfo::new("github", ChatMcpServerStatus::Starting);
    gh.tool_count = Some(2);
    let sentry = ChatMcpServerInfo::new("sentry", ChatMcpServerStatus::Starting);
    let before = vec![gh, sentry];

    let ready = apply_codex_mcp_status_update(
        &before,
        &json!({ "threadId": null, "name": "github", "status": "ready", "error": null, "failureReason": null }),
    );
    assert_eq!(
        server(&ready, "github").status,
        ChatMcpServerStatus::Connected
    );
    assert_eq!(
        server(&ready, "sentry").status,
        ChatMcpServerStatus::Starting
    );
    assert_eq!(ready.len(), 2);
    assert_eq!(server(&ready, "github").tool_count, Some(2));
    // Pure function does not mutate input.
    assert_eq!(
        server(&before, "github").status,
        ChatMcpServerStatus::Starting
    );

    let failed = apply_codex_mcp_status_update(
        &ready,
        &json!({ "threadId": null, "name": "sentry", "status": "failed", "error": "spawn ENOENT", "failureReason": "spawn" }),
    );
    assert_eq!(
        server(&failed, "sentry").status,
        ChatMcpServerStatus::Failed
    );
    assert_eq!(
        server(&failed, "sentry").error.as_deref(),
        Some("spawn ENOENT")
    );

    let cancelled = apply_codex_mcp_status_update(
        &failed,
        &json!({ "threadId": null, "name": "github", "status": "cancelled", "error": null, "failureReason": null }),
    );
    assert_eq!(cancelled.len(), 2);
    assert_eq!(names(&cancelled), vec!["github", "sentry"]);

    let unknown_name = apply_codex_mcp_status_update(
        &cancelled,
        &json!({ "threadId": null, "name": "later-server", "status": "ready", "error": null, "failureReason": null }),
    );
    assert!(
        unknown_name
            .iter()
            .filter(|e| e.name == "later-server")
            .count()
            <= 1
    );
    assert!(names(&unknown_name).contains(&"github"));
    assert!(names(&unknown_name).contains(&"sentry"));

    assert_eq!(
        apply_codex_mcp_status_update(&before, &json!(null)),
        before
    );
    assert_eq!(apply_codex_mcp_status_update(&before, &json!({})), before);
}

#[test]
fn merge_mcp_servers_metadata_and_exhaustive_status_priority_matrix() {
    let mut configured = ChatMcpServerInfo::new("vs-debug", ChatMcpServerStatus::Configured);
    configured.transport = Some("stdio".into());
    configured.scope = Some("global".into());
    configured.description = Some("Visual Studio".into());

    let mut runtime = ChatMcpServerInfo::new("vs_debug", ChatMcpServerStatus::Connected);
    runtime.tool_count = Some(4);

    let mut runtime_only = ChatMcpServerInfo::new("bot-tools", ChatMcpServerStatus::Connected);
    runtime_only.tool_count = Some(1);

    let merged = merge_mcp_servers(&[vec![configured], vec![runtime], vec![runtime_only]]);
    assert_eq!(merged.len(), 2, "{:?}", names(&merged));
    assert_eq!(names(&merged), vec!["bot-tools", "vs-debug"]);
    let vs = server(&merged, "vs-debug");
    assert_eq!(vs.status, ChatMcpServerStatus::Connected);
    assert_eq!(vs.transport.as_deref(), Some("stdio"));
    assert_eq!(vs.scope.as_deref(), Some("global"));
    assert_eq!(vs.description.as_deref(), Some("Visual Studio"));
    assert_eq!(vs.tool_count, Some(4));
    assert_eq!(server(&merged, "bot-tools").tool_count, Some(1));

    // Exhaustive 6x5x2 pairwise priority matrix in both directions.
    let priority = [
        ChatMcpServerStatus::Connected,
        ChatMcpServerStatus::Failed,
        ChatMcpServerStatus::AuthRequired,
        ChatMcpServerStatus::Starting,
        ChatMcpServerStatus::Configured,
        ChatMcpServerStatus::Unknown,
    ];
    for high in 0..priority.len() {
        for low in (high + 1)..priority.len() {
            let strong = ChatMcpServerInfo::new("s", priority[high]);
            let weak = ChatMcpServerInfo::new("s", priority[low]);
            let forward = merge_mcp_servers(&[vec![strong.clone()], vec![weak.clone()]]);
            let backward = merge_mcp_servers(&[vec![weak], vec![strong]]);
            assert_eq!(forward.len(), 1);
            assert_eq!(backward.len(), 1);
            assert_eq!(
                forward[0].status, priority[high],
                "forward {:?} vs {:?}",
                priority[high], priority[low]
            );
            assert_eq!(
                backward[0].status, priority[high],
                "backward {:?} vs {:?}",
                priority[low], priority[high]
            );
        }
    }

    let mut boom = ChatMcpServerInfo::new("a", ChatMcpServerStatus::Failed);
    boom.error = Some("boom".into());
    let quiet = merge_mcp_servers(&[
        vec![ChatMcpServerInfo::new("a", ChatMcpServerStatus::Configured)],
        vec![boom],
    ]);
    assert_eq!(server(&quiet, "a").status, ChatMcpServerStatus::Failed);
    assert_eq!(server(&quiet, "a").error.as_deref(), Some("boom"));
    assert!(merge_mcp_servers(&[]).is_empty());
    assert!(merge_mcp_servers(&[vec![], vec![], vec![]]).is_empty());
    assert!(merge_mcp_servers(&[vec![ChatMcpServerInfo::new(
        "  ",
        ChatMcpServerStatus::Connected
    )]])
    .is_empty());
    assert_eq!(
        merge_mcp_servers(&[
            vec![ChatMcpServerInfo::new("a", ChatMcpServerStatus::Connected)],
            vec![ChatMcpServerInfo::new("a", ChatMcpServerStatus::Connected)],
        ])
        .len(),
        1
    );
}

#[test]
fn merge_skills_capability_summary_and_slash_commands() {
    let merged = merge_skills(&[
        vec![
            ChatSkillInfo {
                name: "agent-browser".into(),
                description: Some("Browser automation".into()),
                scope: None,
            },
            ChatSkillInfo {
                name: "review".into(),
                description: None,
                scope: None,
            },
        ],
        vec![
            ChatSkillInfo {
                name: "logtail-log-query".into(),
                description: Some("Query server logs".into()),
                scope: None,
            },
            ChatSkillInfo {
                name: "review".into(),
                description: Some("Code review".into()),
                scope: None,
            },
        ],
    ]);
    assert_eq!(merged.len(), 3);
    assert_eq!(
        merged.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        vec!["agent-browser", "logtail-log-query", "review"]
    );
    assert_eq!(merged[2].description.as_deref(), Some("Code review"));

    let kept = merge_skills(&[
        vec![ChatSkillInfo {
            name: "a".into(),
            description: Some("kept".into()),
            scope: None,
        }],
        vec![ChatSkillInfo {
            name: "a".into(),
            description: None,
            scope: None,
        }],
    ]);
    assert_eq!(kept[0].description.as_deref(), Some("kept"));
    assert!(merge_skills(&[]).is_empty());
    assert!(merge_skills(&[vec![ChatSkillInfo {
        name: " ".into(),
        description: None,
        scope: None,
    }]])
    .is_empty());

    assert_eq!(format_capability_summary(&ChatCapabilities::default()), "");
    assert_eq!(
        format_capability_summary(&ChatCapabilities {
            mcp_servers: vec![ChatMcpServerInfo::new("a", ChatMcpServerStatus::Connected)],
            skills: vec![],
        }),
        "MCP 1"
    );
    assert_eq!(
        format_capability_summary(&ChatCapabilities {
            mcp_servers: vec![],
            skills: vec![
                ChatSkillInfo {
                    name: "a".into(),
                    description: None,
                    scope: None
                },
                ChatSkillInfo {
                    name: "b".into(),
                    description: None,
                    scope: None
                },
            ],
        }),
        "Skills 2"
    );
    assert_eq!(
        format_capability_summary(&ChatCapabilities {
            mcp_servers: vec![
                ChatMcpServerInfo::new("a", ChatMcpServerStatus::Connected),
                ChatMcpServerInfo::new("b", ChatMcpServerStatus::Configured),
            ],
            skills: vec![ChatSkillInfo {
                name: "s".into(),
                description: None,
                scope: None,
            }],
        }),
        "MCP 2 · Skills 1"
    );

    assert_eq!(
        skill_slash_command("pi", "agent-browser"),
        "/skill:agent-browser "
    );
    assert_eq!(
        skill_slash_command("claude", "agent-browser"),
        "/agent-browser "
    );
    assert_eq!(
        skill_slash_command("codex", "agent-browser"),
        "/agent-browser "
    );
    assert_eq!(
        skill_slash_command("pi", "release-notes"),
        "/skill:release-notes "
    );
    assert!(skill_slash_command("claude", "x").ends_with(' '));
    assert!(skill_slash_command("pi", "").starts_with("/skill:"));
}
