//! Ported from `tests/test-chat-mcp-panel.ts`.

use serde_json::json;

use crate::model::capabilities::{ChatMcpServerInfo, ChatMcpServerStatus};
use crate::model::mcp_panel::{
    degraded_mcp_servers, mcp_failure_message, mcp_server_line, mcp_status_word, mcp_tray_summary,
    mcp_web_url, parse_mcp_status_rows, sign_in_from_answer, McpPanelState, McpPanelStatus,
    McpSourceKind, SignInFinish,
};

#[test]
fn mcp_panel_parsing_transports_secret_stripping_and_envelopes() {
    let rows = parse_mcp_status_rows(&json!([
        { "name": "github", "status": "connected", "source": "user", "tools": [{ "name": "a" }, { "name": "b" }] },
        { "name": "sentry", "status": "pending" },
        { "name": "linear", "status": "needs-auth", "config": { "type": "http" } },
        { "name": "local", "status": "failed", "error": "spawn ENOENT\nat child" },
        { "name": "off", "status": "disabled", "config": { "type": "http" } },
        { "name": "weird", "status": "something-new" },
        { "name": "   ", "status": "connected" },
        "not a row"
    ]));

    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0].name, "github");
    assert_eq!(rows[0].status, McpPanelStatus::Connected);
    assert_eq!(rows[0].tool_count, Some(2));
    assert_eq!(rows[0].source.as_deref(), Some("user"));
    assert_eq!(
        rows[1..4].iter().map(|r| r.status).collect::<Vec<_>>(),
        vec![
            McpPanelStatus::Pending,
            McpPanelStatus::NeedsAuth,
            McpPanelStatus::Failed,
        ]
    );
    assert_eq!(rows[3].error.as_deref(), Some("spawn ENOENT"));
    assert!(!rows[4].enabled);
    assert!(!rows[4].can_reconnect);
    assert!(!rows[4].can_sign_in);
    assert_eq!(rows[5].status, McpPanelStatus::Unreported);
    assert_eq!(rows[2].tool_count, None);

    // Sign-in offered for http, sse, claudeai-proxy only.
    let transports = parse_mcp_status_rows(&json!([
        { "name": "a", "status": "needs-auth", "config": { "type": "http" } },
        { "name": "b", "status": "needs-auth", "config": { "type": "sse" } },
        { "name": "c", "status": "needs-auth", "config": { "type": "claudeai-proxy" } },
        { "name": "d", "status": "needs-auth", "config": { "type": "stdio" } },
        { "name": "e", "status": "needs-auth" }
    ]));
    assert_eq!(
        transports.iter().map(|r| r.can_sign_in).collect::<Vec<_>>(),
        vec![true, true, true, false, false]
    );

    // No config secrets leak into parsed row.
    let secret = parse_mcp_status_rows(&json!([{
        "name": "secret",
        "status": "needs-auth",
        "config": {
            "type": "http",
            "url": "https://example.test/mcp",
            "headers": { "Authorization": "Bearer super-secret" },
            "oauth": { "clientSecret": "nope" }
        }
    }]));
    assert_eq!(secret.len(), 1);
    let debug = format!("{:?}", secret[0]);
    assert!(!debug.contains("super-secret"), "{debug}");
    assert!(!debug.contains("example.test"), "{debug}");
    assert!(!debug.contains("clientSecret"), "{debug}");

    // Array or mcpServers envelope.
    assert_eq!(
        parse_mcp_status_rows(&json!({ "mcpServers": [{ "name": "a", "status": "connected" }] }))
            .len(),
        1
    );
    assert!(parse_mcp_status_rows(&json!(null)).is_empty());
    assert!(parse_mcp_status_rows(&json!({ "nope": 1 })).is_empty());
}

#[test]
fn mcp_panel_words_tray_guards_degraded_and_live_signin() {
    assert_eq!(mcp_status_word(McpPanelStatus::Connected), "Connected");
    assert_eq!(mcp_status_word(McpPanelStatus::NeedsAuth), "Needs sign-in");
    assert_eq!(mcp_status_word(McpPanelStatus::Unreported), "No status");

    let connected_rows = parse_mcp_status_rows(&json!([
        { "name": "a", "status": "connected", "tools": [{}] },
        { "name": "b", "status": "connected", "tools": [{}, {}, {}] },
        { "name": "c", "status": "connected" }
    ]));
    assert_eq!(mcp_server_line(&connected_rows[0]), "1 tool");
    assert_eq!(mcp_server_line(&connected_rows[1]), "3 tools");
    assert_eq!(mcp_server_line(&connected_rows[2]), "Connected");

    let failed_rows = parse_mcp_status_rows(&json!([
        { "name": "a", "status": "failed", "error": "boom" },
        { "name": "b", "status": "failed" }
    ]));
    assert_eq!(mcp_server_line(&failed_rows[0]), "Failed: boom");
    assert_eq!(mcp_server_line(&failed_rows[1]), "Failed");

    let summary = mcp_tray_summary(&parse_mcp_status_rows(&json!([
        { "name": "a", "status": "connected" },
        { "name": "b", "status": "connected" },
        { "name": "c", "status": "needs-auth" },
        { "name": "d", "status": "failed" },
        { "name": "e", "status": "disabled" }
    ])));
    assert_eq!(summary.connected, 2);
    assert_eq!(summary.needs_auth, 1);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.text, "2 connected · 1 need sign-in · 1 failed");
    assert_eq!(
        mcp_tray_summary(&parse_mcp_status_rows(&json!([
            { "name": "a", "status": "disabled" }
        ])))
        .text,
        ""
    );

    // Guards.
    assert_eq!(
        mcp_web_url("https://example.test/auth").as_deref(),
        Some("https://example.test/auth")
    );
    assert_eq!(
        mcp_web_url("http://localhost:1234/callback").as_deref(),
        Some("http://localhost:1234/callback")
    );
    assert_eq!(mcp_web_url("javascript:alert(1)"), None);
    assert_eq!(mcp_web_url("file:///C:/Windows"), None);
    assert_eq!(mcp_web_url("not a url"), None);

    assert_eq!(mcp_failure_message(Some("first\nsecond")).as_deref(), Some("first"));
    assert_eq!(mcp_failure_message(Some("")), None);
    assert_eq!(mcp_failure_message(None), None);
    assert_eq!(
        mcp_failure_message(Some(&"x".repeat(500)))
            .as_deref()
            .map(str::len),
        Some(300)
    );

    // Degraded rows.
    let cfg = ChatMcpServerInfo::new("a", ChatMcpServerStatus::Configured);
    assert_eq!(
        degraded_mcp_servers(std::slice::from_ref(&cfg), true)[0].status,
        McpPanelStatus::Unreported
    );
    assert_eq!(
        degraded_mcp_servers(&[cfg], false)[0].status,
        McpPanelStatus::NotStarted
    );

    let mut s_a = ChatMcpServerInfo::new("a", ChatMcpServerStatus::Connected);
    s_a.tool_count = Some(4);
    s_a.scope = Some("project".into());
    let s_b = ChatMcpServerInfo::new("b", ChatMcpServerStatus::AuthRequired);
    let mut s_c = ChatMcpServerInfo::new("c", ChatMcpServerStatus::Failed);
    s_c.error = Some("nope".into());
    let s_d = ChatMcpServerInfo::new("d", ChatMcpServerStatus::Starting);
    let s_e = ChatMcpServerInfo::new("e", ChatMcpServerStatus::Unknown);
    let deg = degraded_mcp_servers(&[s_a, s_b, s_c, s_d, s_e], true);
    assert_eq!(
        deg.iter().map(|s| s.status).collect::<Vec<_>>(),
        vec![
            McpPanelStatus::Connected,
            McpPanelStatus::NeedsAuth,
            McpPanelStatus::Failed,
            McpPanelStatus::Pending,
            McpPanelStatus::Unreported,
        ]
    );
    assert_eq!(deg[0].tool_count, Some(4));
    assert_eq!(deg[0].source.as_deref(), Some("project"));
    assert_eq!(deg[2].error.as_deref(), Some("nope"));

    // Sign-in answers.
    let cb = sign_in_from_answer(
        "github",
        &json!({ "authUrl": "https://example.test/auth", "callbackExpected": true }),
    )
    .expect("callback sign-in");
    assert_eq!(cb.server, "github");
    assert_eq!(cb.url, "https://example.test/auth");
    assert_eq!(cb.finish, SignInFinish::Callback);

    let ext = sign_in_from_answer("github", &json!({ "authUrl": "https://example.test/auth" }))
        .expect("external sign-in");
    assert_eq!(ext.finish, SignInFinish::External);

    assert_eq!(
        sign_in_from_answer("no-url", &json!({ "callbackExpected": true })),
        None
    );
    assert_eq!(
        sign_in_from_answer(
            "github",
            &json!({ "authUrl": "javascript:alert(1)", "callbackExpected": true })
        ),
        None
    );

    // Unreadable live status answer fails rather than claiming empty list.
    let mut panel = McpPanelState::new();
    panel.open_live();
    let (cycle, _) = panel.begin_refresh().unwrap();
    panel.apply_live_list(cycle, &json!({ "servers": [] }));
    assert!(panel.used_fallback);
    assert!(panel.fallback_reason.contains("cannot read"));
    assert_eq!(panel.source, McpSourceKind::Reported);

    // Wrapped mcpServers and real empty array succeed.
    let mut panel2 = McpPanelState::new();
    panel2.open_live();
    let (c2, _) = panel2.begin_refresh().unwrap();
    panel2.apply_live_list(
        c2,
        &json!({ "mcpServers": [{ "name": "github", "status": "connected" }] }),
    );
    assert!(!panel2.used_fallback);
    assert_eq!(panel2.servers.len(), 1);
    assert_eq!(panel2.servers[0].status, McpPanelStatus::Connected);

    let (c3, _) = panel2.begin_refresh().unwrap();
    panel2.apply_live_list(c3, &json!([]));
    assert!(!panel2.used_fallback);
    assert!(panel2.servers.is_empty());
}
