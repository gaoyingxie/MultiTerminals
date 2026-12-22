use super::*;
use mt_plugin_bots::mcp_tools::{self, BotMcpServerSummary, BotMcpTransport};
use mt_plugin_bots::skills_manage::{BotSkillScope, BotSkillSummary};
use std::collections::BTreeMap;


fn skill(key: &str, slug: &str, name: &str, scope: BotSkillScope, enabled: bool) -> BotSkillSummary {
    BotSkillSummary {
        key: key.into(),
        slug: slug.into(),
        name: name.into(),
        description: "desc".into(),
        scope,
        enabled,
        editable: true,
        toggleable: true,
        mounted: false,
        mount_mode: None,
        mount_name: None,
        project_name: None,
        project_path: None,
        source_label: None,
        source_path: "/tmp".into(),
        file_count: 1,
        updated_at: None,
    }
}

#[test]
fn slugify_and_validate_skill_slugs() {
    assert_eq!(slugify_skill_name("PR Review Helper"), "pr-review-helper");
    assert_eq!(slugify_skill_name("  Code   Review! v2  "), "code-review-v2");
    assert_eq!(slugify_skill_name("---my_skill_1---"), "my_skill_1");
    assert_eq!(slugify_skill_name("___leading_underscore"), "leading_underscore");
    assert_eq!(slugify_skill_name("中文标题"), "");
    assert_eq!(slugify_skill_name(&"a".repeat(80)).len(), 64);
    assert_eq!(slugify_skill_name(&format!("{}-tail", "a".repeat(63))), "a".repeat(63));

    assert_eq!(validate_skill_slug("  PR-Review_01  "), Ok("pr-review_01".into()));
    assert_eq!(validate_skill_slug("a"), Ok("a".into()));
    assert!(validate_skill_slug("").is_err());
    assert!(validate_skill_slug(".").is_err());
    assert!(validate_skill_slug("..").is_err());
    assert!(validate_skill_slug("foo..bar").is_err());
    assert!(validate_skill_slug("foo/bar").is_err());
    assert!(validate_skill_slug("foo\\bar").is_err());
    assert!(validate_skill_slug("-leading-dash").is_err());
    assert!(validate_skill_slug("has space").is_err());
    assert!(validate_skill_slug(&"a".repeat(65)).is_err());
    for reserved in ["con", "CON", "prn", "aux", "nul", "com1", "COM9", "lpt1", "LPT9"] {
        assert!(validate_skill_slug(reserved).is_err(), "{reserved}");
    }
    assert_eq!(validate_skill_slug("con-helper"), Ok("con-helper".into()));
}

#[test]
fn parses_frontmatter_quotes_escapes_and_block_scalars() {
    let crlf = "\u{feff}---\r\nname: \"pr-review-helper\"\r\ndescription: 'Reviews PRs with ''strict'' checks'\r\nmetadata:\r\n  name: nested-should-not-override\r\n---\r\n\r\n# PR Review Helper\r\n\r\nBody paragraph.";
    let parsed = parse_skill_frontmatter(crlf);
    assert_eq!(parsed.name.as_deref(), Some("pr-review-helper"));
    assert_eq!(parsed.description.as_deref(), Some("Reviews PRs with 'strict' checks"));
    assert_eq!(parsed.body, "# PR Review Helper\n\nBody paragraph.");

    let folded = "---\nname: release-audit\ndescription: >-\n  Verify changelog entries,\n  version numbers, and tag state.\n---\nBody line 1\nBody line 2";
    let parsed = parse_skill_frontmatter(folded);
    assert_eq!(
        parsed.description.as_deref(),
        Some("Verify changelog entries, version numbers, and tag state.")
    );
    assert_eq!(parsed.body, "Body line 1\nBody line 2");

    let literal = "---\nname: \"quoted \\\"skill\\\"\\\\path\"\ndescription: |\n  Line one\n  Line two\n---\nContent";
    let parsed = parse_skill_frontmatter(literal);
    assert_eq!(parsed.name.as_deref(), Some("quoted \"skill\"\\path"));
    assert_eq!(parsed.description.as_deref(), Some("Line one\nLine two"));
    assert_eq!(parsed.body, "Content");
}

#[test]
fn frontmatter_falls_back_to_heading_and_ignores_code_fences() {
    let doc = "```bash\n# Not a heading inside fence\n```\n\n## Subheading first\n# Actual Skill Title\n\nDetails here.";
    let parsed = parse_skill_frontmatter(doc);
    assert_eq!(parsed.name.as_deref(), Some("Actual Skill Title"));
    assert_eq!(parsed.description, None);
    let plain = "Just plain instructions without headings.";
    assert_eq!(parse_skill_frontmatter(plain).name, None);
    assert_eq!(parse_skill_frontmatter(plain).body, plain);
    let unclosed = "---\nname: broken\n# Fallback Heading\nBody";
    let parsed = parse_skill_frontmatter(unclosed);
    assert_eq!(parsed.name.as_deref(), Some("Fallback Heading"));
    assert_eq!(parsed.body, unclosed);
}

#[test]
fn default_skill_markdown_round_trips_through_frontmatter() {
    let md = build_default_skill_markdown(
        "pr-review-helper",
        Some("PR Review Helper"),
        Some("Review diffs for edge cases: bugs & regressions."),
    );
    assert!(md.contains("# PR Review Helper"));
    assert!(md.contains("## When to use"));
    assert!(md.contains("## Workflow"));
    assert!(md.contains("## Rules"));
    let parsed = parse_skill_frontmatter(&md);
    assert_eq!(parsed.name.as_deref(), Some("pr-review-helper"));
    assert_eq!(
        parsed.description.as_deref(),
        Some("Review diffs for edge cases: bugs & regressions.")
    );
    assert!(build_default_skill_markdown("bug_triage", None, None).contains("# Bug Triage"));
}

#[test]
fn counts_and_filters_skills_without_mutating_input() {
    let fixture = vec![
        skill("g-1", "global-z", "Zebra Global", BotSkillScope::Global, true),
        skill("p-1", "proj-disabled", "Alpha Project", BotSkillScope::Project, false),
        skill("b-1", "bot-disabled", "Alpha Bot", BotSkillScope::Bot, false),
        skill("b-2", "bot-enabled", "Zeta Bot", BotSkillScope::Bot, true),
        skill("p-2", "proj-enabled", "Beta Project", BotSkillScope::Project, true),
    ];
    let counts = count_skills_by_scope(&fixture);
    assert_eq!(counts.all, 5);
    assert_eq!(counts.bot, 2);
    assert_eq!(counts.project, 2);
    assert_eq!(counts.global, 1);
    assert_eq!(counts.enabled, 3);
    assert_eq!(counts.disabled, 2);
    let all_list = filter_bot_skills(&fixture, None, "");
    let all: Vec<&str> = all_list.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(all, vec!["b-2", "b-1", "p-2", "p-1", "g-1"]);
    let project_list = filter_bot_skills(&fixture, Some(BotSkillScope::Project), "project");
    let project: Vec<&str> = project_list.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(project.len(), 2);
    assert!(filter_bot_skills(&fixture, Some(BotSkillScope::Bot), "LOCAL").is_empty());
    assert_eq!(fixture[0].key, "g-1");
}

#[test]
fn command_args_round_trip_windows_paths_and_quotes() {
    assert_eq!(
        parse_command_args("-y \"@modelcontextprotocol/server-filesystem\" \"C:\\My Projects\\App\""),
        vec!["-y", "@modelcontextprotocol/server-filesystem", "C:\\My Projects\\App"]
    );
    assert_eq!(
        parse_command_args("C:\\Users\\name\\dir --flag"),
        vec!["C:\\Users\\name\\dir", "--flag"]
    );
    assert_eq!(
        parse_command_args("'C:\\Single Quoted\\Path' --say \"hello \\\"world\\\"\""),
        vec!["C:\\Single Quoted\\Path", "--say", "hello \"world\""]
    );
    assert_eq!(
        parse_command_args("foo \"\" --root=\"C:\\Program Files\\App\""),
        vec!["foo", "", "--root=C:\\Program Files\\App"]
    );
    assert_eq!(parse_command_args("   "), Vec::<String>::new());
    let vectors: Vec<Vec<&str>> = vec![
        vec!["-y", "@modelcontextprotocol/server-filesystem", "C:\\My Projects\\App"],
        vec!["C:\\Users\\name\\dir", "--port=3000"],
        vec!["say \"hi\"", "it's ok", "C:\\Trailing Slash\\"],
        vec!["a\\\"b", "", "plain"],
    ];
    for vector in vectors {
        let owned: Vec<String> = vector.iter().map(|s| s.to_string()).collect();
        let formatted = format_command_args(&owned);
        assert_eq!(parse_command_args(&formatted), owned);
    }
    assert_eq!(
        format_command_args(&["C:\\Users\\name\\dir".to_string()]),
        "C:\\Users\\name\\dir"
    );
}

#[test]
fn presets_are_complete_and_valid() {
    assert!((8..=10).contains(&MCP_SERVER_PRESETS.len()));
    let expected_ids = [
        "github", "linear", "notion", "context7", "playwright", "filesystem", "fetch",
        "postgres", "slack",
    ];
    let ids: Vec<&str> = MCP_SERVER_PRESETS.iter().map(|p| p.id).collect();
    assert_eq!(ids, expected_ids);
    for preset in &MCP_SERVER_PRESETS {
        assert!(mcp_tools::validate_mcp_server_name(preset.name).is_ok());
        assert!(!preset.label.trim().is_empty());
        assert!(!preset.description.trim().is_empty());
        assert!(["code", "docs", "browser", "data", "team"].contains(&preset.category));
        match preset.transport {
            BotMcpTransport::Http => assert!(preset.url.is_some_and(|u| u.starts_with("https://"))),
            BotMcpTransport::Stdio => {
                assert!(preset.command.is_some_and(|c| !c.trim().is_empty()));
                assert!(!preset.args.is_empty());
            }
        }
    }
    let github = MCP_SERVER_PRESETS.iter().find(|p| p.id == "github").unwrap();
    assert_eq!(github.suggested_secret_keys, &["GITHUB_PERSONAL_ACCESS_TOKEN"]);
    let slack = MCP_SERVER_PRESETS.iter().find(|p| p.id == "slack").unwrap();
    assert_eq!(slack.suggested_secret_keys, &["SLACK_BOT_TOKEN", "SLACK_TEAM_ID"]);
    let linear = MCP_SERVER_PRESETS.iter().find(|p| p.id == "linear").unwrap();
    assert_eq!(linear.suggested_secret_keys, &["Authorization"]);
}

#[test]
fn mcp_json_import_handles_all_supported_shapes() {
    let claude = r#"{
        "mcpServers": {
            "github": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": { "GITHUB_PERSONAL_ACCESS_TOKEN": "ghp_super_secret" }
            },
            "linear": {
                "url": "https://mcp.linear.app/mcp",
                "headers": { "Authorization": "Bearer lin_secret_token" }
            }
        }
    }"#;
    let r1 = parse_mcp_json_import(claude);
    assert!(r1.ok);
    assert!(r1.warnings.is_empty());
    assert_eq!(r1.servers.len(), 2);
    assert_eq!(r1.servers[0].transport, BotMcpTransport::Stdio);
    assert_eq!(r1.servers[0].command.as_deref(), Some("npx"));
    assert_eq!(r1.servers[0].args, vec!["-y", "@modelcontextprotocol/server-github"]);
    assert_eq!(
        r1.servers[0].env.get("GITHUB_PERSONAL_ACCESS_TOKEN").map(String::as_str),
        Some("ghp_super_secret")
    );
    assert_eq!(r1.servers[1].transport, BotMcpTransport::Http);
    assert_eq!(r1.servers[1].url.as_deref(), Some("https://mcp.linear.app/mcp"));

    let r2a = parse_mcp_json_import(
        r#"{"servers":{"notion":{"serverUrl":"https://mcp.notion.com/mcp","disabled":true}}}"#,
    );
    assert!(r2a.ok);
    assert_eq!(r2a.servers[0].name, "notion");
    assert!(!r2a.servers[0].enabled);
    assert_eq!(r2a.servers[0].url.as_deref(), Some("https://mcp.notion.com/mcp"));

    let r2b = parse_mcp_json_import(
        r#"[{"name":"fetch","command":"uvx","args":["mcp-server-fetch"]},{"name":"docs","httpUrl":"https://docs.example.com/mcp"}]"#,
    );
    assert!(r2b.ok);
    assert_eq!(r2b.servers[0].name, "fetch");
    assert_eq!(r2b.servers[0].transport, BotMcpTransport::Stdio);
    assert_eq!(r2b.servers[1].transport, BotMcpTransport::Http);

    let single_default = parse_mcp_json_import(r#"{"url":"https://example.com/mcp"}"#);
    assert!(single_default.ok);
    assert_eq!(single_default.servers[0].name, "imported-mcp");
    let single_named = parse_mcp_json_import(
        r#"{"name":"local-fs","command":"npx","args":["-y","server"]}"#,
    );
    assert_eq!(single_named.servers[0].name, "local-fs");
}

#[test]
fn mcp_json_import_rejects_bad_entries_with_warnings() {
    assert!(!parse_mcp_json_import("   ").ok);
    let bad = parse_mcp_json_import("{not json");
    assert!(!bad.ok);
    assert!(bad.error.unwrap_or_default().contains("Invalid JSON"));
    assert!(!parse_mcp_json_import("{}").ok);
    assert!(!parse_mcp_json_import(r#"{"mcpServers":{}}"#).ok);
    let mixed = r#"{
        "mcpServers": {
            "bad.dotted.name": { "url": "https://example.com/mcp" },
            "evil_scheme": { "url": "javascript:alert(1)" },
            "file_scheme": { "url": "file:///etc/passwd" },
            "bad_cmd": { "command": "npx\nrm -rf" },
            "bad_env": {
                "command": "npx",
                "args": ["-y", "ok"],
                "env": { "BAD=KEY": "1", "GOOD_KEY": "secret-val" }
            },
            "BAD_ENV": { "command": "uvx", "args": ["duplicate-case"] }
        }
    }"#;
    let res = parse_mcp_json_import(mixed);
    assert!(res.ok);
    assert_eq!(res.servers.len(), 1);
    assert_eq!(res.servers[0].name, "bad_env");
    assert!(!res.servers[0].env.contains_key("BAD=KEY"));
    assert_eq!(res.servers[0].env.get("GOOD_KEY").map(String::as_str), Some("secret-val"));
    assert!(res.warnings.len() >= 6);
}

#[test]
fn preview_redacts_secret_values_and_url_credentials() {
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".into(), "Bearer super_secret_token_value".into());
    headers.insert("X-Workspace-Key".into(), "another_secret_value".into());
    let http = ParsedMcpImportServer {
        name: "linear".into(),
        transport: BotMcpTransport::Http,
        enabled: true,
        url: Some("https://user:topsecretpass@mcp.linear.app/mcp?token=very_secret_query".into()),
        headers,
        command: None,
        args: vec![],
        env: BTreeMap::new(),
    };
    let preview = redact_imported_server_for_preview(&http);
    assert_eq!(preview.header_names, vec!["Authorization", "X-Workspace-Key"]);
    assert!(preview.env_names.is_empty());
    assert!(preview.has_secrets);
    assert_eq!(preview.secret_key_count, 2);
    let json = serde_json::to_string(&preview).unwrap();
    assert!(!json.contains("super_secret_token_value"));
    assert!(!json.contains("another_secret_value"));
    assert!(!json.contains("topsecretpass"));
    assert!(!json.contains("very_secret_query"));

    let mut env = BTreeMap::new();
    env.insert("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "ghp_1234567890_secret".into());
    let stdio = ParsedMcpImportServer {
        name: "github".into(),
        transport: BotMcpTransport::Stdio,
        enabled: true,
        url: None,
        headers: BTreeMap::new(),
        command: Some("npx".into()),
        args: vec!["-y".into(), "@modelcontextprotocol/server-github".into()],
        env,
    };
    let preview = redact_imported_server_for_preview(&stdio);
    assert_eq!(preview.env_names, vec!["GITHUB_PERSONAL_ACCESS_TOKEN"]);
    assert!(preview.has_secrets);
    assert!(!serde_json::to_string(&preview).unwrap().contains("ghp_1234567890_secret"));
}

#[test]
fn agent_injection_copy_covers_all_agents() {
    let pi = describe_agent_mcp_injection("pi");
    assert!(pi.headline.contains("MT_PI_BOT_TOOLS"));
    assert!(pi.detail.contains("deletes"));
    let claude = describe_agent_mcp_injection("claude");
    assert!(claude.headline.contains("--mcp-config"));
    let codex = describe_agent_mcp_injection("codex");
    assert!(codex.detail.contains("thread/start"));
    assert!(codex.detail.to_lowercase().contains("skip"));
    let other = describe_agent_mcp_injection("custom");
    assert!(!other.headline.is_empty());
}

#[test]
fn mcp_form_validation_rejects_bad_inputs_and_parses_secrets() {
    let mut draft = McpFormDraft {
        name: "github".into(),
        transport: BotMcpTransport::Stdio,
        command: "npx".into(),
        args: "-y \"@modelcontextprotocol/server-github\" \"C:\\My Projects\\App\"".into(),
        ..Default::default()
    };
    draft
        .env
        .insert("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "ghp_secret".into());
    let input = validate_mcp_form("bot_1", &draft).unwrap();
    assert_eq!(input.bot_id, "bot_1");
    assert_eq!(input.name, "github");
    assert_eq!(
        input.args.as_deref(),
        Some(&["-y".to_string(), "@modelcontextprotocol/server-github".to_string(), "C:\\My Projects\\App".to_string()][..])
    );
    assert_eq!(
        input.env.as_ref().and_then(|m| m.get("GITHUB_PERSONAL_ACCESS_TOKEN")).map(String::as_str),
        Some("ghp_secret")
    );
    assert_eq!(input.headers, None);
    assert_eq!(input.replace_secrets, None);

    let bad_name = McpFormDraft {
        name: "bad.name".into(),
        ..draft.clone()
    };
    assert!(validate_mcp_form("bot_1", &bad_name).is_err());

    let http = McpFormDraft {
        name: "linear".into(),
        transport: BotMcpTransport::Http,
        url: "https://mcp.linear.app/mcp".into(),
        ..Default::default()
    };
    let input = validate_mcp_form("bot_1", &http).unwrap();
    assert_eq!(input.url.as_deref(), Some("https://mcp.linear.app/mcp"));
    assert_eq!(input.command, None);

    let bad_http = McpFormDraft {
        name: "evil".into(),
        transport: BotMcpTransport::Http,
        url: "javascript:alert(1)".into(),
        ..Default::default()
    };
    assert!(validate_mcp_form("bot_1", &bad_http).is_err());
    let no_command = McpFormDraft {
        name: "x".into(),
        transport: BotMcpTransport::Stdio,
        ..Default::default()
    };
    assert!(validate_mcp_form("bot_1", &no_command).is_err());
    let mut clearing = http.clone();
    clearing.replace_secrets = true;
    let input = validate_mcp_form("bot_1", &clearing).unwrap();
    assert_eq!(input.replace_secrets, Some(true));
    assert_eq!(input.headers, Some(BTreeMap::new()));
    assert_eq!(input.env, Some(BTreeMap::new()));
}

#[test]
fn secret_masking_and_key_value_parsing_never_echo_values() {
    assert_eq!(mask_secret(""), "");
    assert_eq!(mask_secret("super-secret"), MASKED_SECRET);
    assert!(!mask_secret("super-secret").contains("super-secret"));
    let summary = BotMcpServerSummary {
        name: "linear".into(),
        transport: BotMcpTransport::Http,
        enabled: true,
        url: Some("https://mcp.linear.app/mcp".into()),
        command: None,
        args: vec![],
        credential_id: Some("cred_1".into()),
        env_credential_id: None,
        header_names: vec!["Authorization".into()],
        env_names: vec![],
        has_credentials: true,
    };
    let rows = masked_secret_rows(&summary);
    assert_eq!(rows, vec![format!("Authorization: {MASKED_SECRET}")]);
    assert!(!rows.join("\n").contains("Bearer"));

    let parsed = parse_key_value_lines("Authorization=Bearer x\nX-Key = v", "Header").unwrap();
    assert_eq!(parsed.get("Authorization").map(String::as_str), Some("Bearer x"));
    assert_eq!(parsed.get("X-Key").map(String::as_str), Some("v"));
    assert!(parse_key_value_lines("no_equals", "Header").is_err());
    assert!(parse_key_value_lines("Bad:Name=1", "Header").is_err());
    assert!(parse_key_value_lines("NO_ENV", "Env").is_err());
}

#[test]
fn mcp_conflict_detection_flags_duplicates_and_shared_targets() {
    let mut a = BotMcpServerSummary {
        name: "linear".into(),
        transport: BotMcpTransport::Http,
        enabled: true,
        url: Some("https://mcp.linear.app/mcp".into()),
        command: None,
        args: vec![],
        credential_id: None,
        env_credential_id: None,
        header_names: vec![],
        env_names: vec![],
        has_credentials: false,
    };
    let mut b = BotMcpServerSummary {
        name: "Linear".into(),
        ..a.clone()
    };
    let conflicts = detect_mcp_tool_conflicts(&[a.clone(), b.clone()]);
    assert!(conflicts.get("linear").unwrap().contains("Duplicate server name"));
    assert!(conflicts.get("Linear").unwrap().contains("Duplicate server name"));
    b.name = "linear2".into();
    let conflicts = detect_mcp_tool_conflicts(&[a.clone(), b]);
    assert!(conflicts.get("linear").unwrap().contains("Shares target"));
    a.enabled = false;
    let conflicts = detect_mcp_tool_conflicts(&[a, BotMcpServerSummary {
        name: "linear2".into(),
        transport: BotMcpTransport::Http,
        enabled: true,
        url: Some("https://mcp.linear.app/mcp".into()),
        command: None,
        args: vec![],
        credential_id: None,
        env_credential_id: None,
        header_names: vec![],
        env_names: vec![],
        has_credentials: false,
    }]);
    assert!(!conflicts.contains_key("linear"));
}
