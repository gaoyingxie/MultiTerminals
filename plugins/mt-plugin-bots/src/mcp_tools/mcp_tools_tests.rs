use super::*;
use std::fs;
use crate::secrets_dpapi::write_secret_map;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mt-bots-mcp-test-{label}-{}-{n}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn sample_http_server(name: &str, url: &str) -> BotMcpServerConfig {
    BotMcpServerConfig {
        name: name.to_string(),
        transport: BotMcpTransport::Http,
        url: Some(url.to_string()),
        credential_id: Some("cred_01".to_string()),
        command: None,
        args: Vec::new(),
        env_credential_id: None,
        enabled: true,
        header_names: vec!["Authorization".to_string()],
        env_names: Vec::new(),
        extra: serde_json::Map::new(),
    }
}

fn sample_stdio_server(name: &str, cmd: &str, args: &[&str]) -> BotMcpServerConfig {
    BotMcpServerConfig {
        name: name.to_string(),
        transport: BotMcpTransport::Stdio,
        url: None,
        credential_id: None,
        command: Some(cmd.to_string()),
        args: args.iter().map(|s| (*s).to_string()).collect(),
        env_credential_id: Some("cred_02".to_string()),
        enabled: true,
        header_names: Vec::new(),
        env_names: vec!["PG_URL".to_string()],
        extra: serde_json::Map::new(),
    }
}

#[test]
fn tools_json_roundtrip_preserves_fields_and_extra() {
    let bot_home = temp_dir("tools-roundtrip");

    let mut http = sample_http_server("context7", "https://mcp.context7.com/mcp");
    http.extra
        .insert("futureHint".to_string(), serde_json::json!("keep-me"));
    let stdio = sample_stdio_server(
        "postgres-ro",
        "npx",
        &["-y", "@modelcontextprotocol/server-postgres"],
    );

    let mut file = BotToolsFile {
        version: BOT_TOOLS_VERSION,
        servers: vec![http.clone(), stdio.clone()],
        preserved_servers: Vec::new(),
        extra: serde_json::Map::new(),
    };
    file.extra
        .insert("futureTopLevel".to_string(), serde_json::json!(42));

    save_bot_tools(&bot_home, &file).expect("save tools.json");
    let loaded = load_bot_tools(&bot_home);

    assert_eq!(loaded.version, BOT_TOOLS_VERSION);
    assert_eq!(loaded.servers, vec![http, stdio]);
    assert_eq!(
        loaded.extra.get("futureTopLevel"),
        Some(&serde_json::json!(42))
    );

    let _ = fs::remove_dir_all(&bot_home);
}

#[test]
fn tools_json_rejects_invalid_and_duplicate_names() {
    let bot_home = temp_dir("tools-invalid");
    let bad_names = [
        "",
        " ",
        "has space",
        "../evil",
        "dir/name",
        "dir\\name",
        "has.dot",
        "-leading-dash",
        "a:b",
        "name\nnewline",
    ];

    for bad in bad_names {
        assert!(
            validate_mcp_server_name(bad).is_err(),
            "expected invalid server name to fail: {bad:?}"
        );
        let file = BotToolsFile {
            servers: vec![sample_http_server(bad, "https://example.com/mcp")],
            ..Default::default()
        };
        assert!(save_bot_tools(&bot_home, &file).is_err());
    }

    // Case-insensitive duplicates must be rejected.
    let dup_file = BotToolsFile {
        servers: vec![
            sample_http_server("Context7", "https://mcp.context7.com/mcp"),
            sample_http_server("context7", "https://mcp2.context7.com/mcp"),
        ],
        ..Default::default()
    };
    let err = save_bot_tools(&bot_home, &dup_file).expect_err("duplicate names must fail");
    assert!(err.contains("duplicate"), "unexpected error: {err}");

    // Invalid HTTP URL scheme is rejected.
    let bad_url_file = BotToolsFile {
        servers: vec![sample_http_server("bad_url", "file:///etc/passwd")],
        ..Default::default()
    };
    assert!(save_bot_tools(&bot_home, &bad_url_file).is_err());

    let _ = fs::remove_dir_all(&bot_home);
}

#[test]
fn claude_windows_cmd_shim_wrapping_and_double_escaping() {
    let mut env = BTreeMap::new();
    env.insert("PG_URL".to_string(), "postgres://localhost/db".to_string());

    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_string(), "Bearer tok-123".to_string());

    let servers = vec![
        ResolvedBotMcpServer {
            name: "npx-srv".to_string(),
            transport: BotMcpTransport::Stdio,
            url: None,
            headers: BTreeMap::new(),
            command: Some("npx".to_string()),
            args: vec![
                "-y".to_string(),
                "pkg@1.0&foo|bar<baz>qux^hat(1)%PATH%".to_string(),
            ],
            env: env.clone(),
        },
        ResolvedBotMcpServer {
            name: "pnpm-cmd".to_string(),
            transport: BotMcpTransport::Stdio,
            url: None,
            headers: BTreeMap::new(),
            command: Some(r"C:\Program Files\nodejs\pnpm.CMD".to_string()),
            args: vec!["dlx".to_string(), "a&b".to_string()],
            env: BTreeMap::new(),
        },
        ResolvedBotMcpServer {
            name: "native-bin".to_string(),
            transport: BotMcpTransport::Stdio,
            url: None,
            headers: BTreeMap::new(),
            command: Some("uvx".to_string()),
            args: vec!["mcp-server&test".to_string()],
            env: BTreeMap::new(),
        },
        ResolvedBotMcpServer {
            name: "context7".to_string(),
            transport: BotMcpTransport::Http,
            url: Some("https://mcp.context7.com/mcp".to_string()),
            headers,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
        },
    ];

    assert!(is_windows_cmd_shim("npx"));
    assert!(is_windows_cmd_shim("NPX.CMD"));
    assert!(is_windows_cmd_shim("npm"));
    assert!(is_windows_cmd_shim("pnpm"));
    assert!(is_windows_cmd_shim("pnpx.cmd"));
    assert!(is_windows_cmd_shim("yarn"));
    assert!(is_windows_cmd_shim(r"C:\tools\yarn.cmd"));
    assert!(!is_windows_cmd_shim("node"));
    assert!(!is_windows_cmd_shim("uvx"));

    // Verify exact triple-caret escaping for every metacharacter in `&|<>^()%`.
    assert_eq!(
        escape_cmd_shim_arg("&|<>^()%"),
        "^^^&^^^|^^^<^^^>^^^^^^^(^^^)^^^%"
    );

    let win_cfg = build_claude_mcp_config(&servers, true);
    let mcp = win_cfg["mcpServers"].as_object().expect("mcpServers map");

    // npx wrapped via `cmd /c` with double-escaped metacharacters
    assert_eq!(mcp["npx-srv"]["command"], "cmd");
    assert_eq!(
        mcp["npx-srv"]["args"],
        serde_json::json!([
            "/c",
            "npx",
            "-y",
            "pkg@1.0^^^&foo^^^|bar^^^<baz^^^>qux^^^^hat^^^(1^^^)^^^%PATH^^^%"
        ])
    );
    assert_eq!(mcp["npx-srv"]["env"]["PG_URL"], "postgres://localhost/db");

    // pnpm.CMD with path wrapped via `cmd /c`
    assert_eq!(mcp["pnpm-cmd"]["command"], "cmd");
    assert_eq!(
        mcp["pnpm-cmd"]["args"],
        serde_json::json!(["/c", r"C:\Program Files\nodejs\pnpm.CMD", "dlx", "a^^^&b"])
    );

    // Non-shim binary is NOT wrapped
    assert_eq!(mcp["native-bin"]["command"], "uvx");
    assert_eq!(
        mcp["native-bin"]["args"],
        serde_json::json!(["mcp-server&test"])
    );

    // HTTP server preserved with headers
    assert_eq!(mcp["context7"]["type"], "http");
    assert_eq!(mcp["context7"]["url"], "https://mcp.context7.com/mcp");
    assert_eq!(mcp["context7"]["headers"]["Authorization"], "Bearer tok-123");

    // On non-Windows, `npx` is NOT wrapped with `cmd /c`.
    let unix_cfg = build_claude_mcp_config(&servers, false);
    assert_eq!(unix_cfg["mcpServers"]["npx-srv"]["command"], "npx");
    assert_eq!(
        unix_cfg["mcpServers"]["npx-srv"]["args"],
        serde_json::json!(["-y", "pkg@1.0&foo|bar<baz>qux^hat(1)%PATH%"])
    );
}

#[test]
fn codex_detects_owner_stdio_conflicts_and_skips_colliding_http_servers() {
    let owner_toml = r#"
# Owner Codex configuration
model = "o3"

[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]

[mcp_servers."local-db"]
command = 'node' # inline comment

[mcp_servers.docs]
url = "https://docs.example.com/mcp"

[mcp_servers]
inline-tool = { command = "uvx", args = ["tool"] }
dotted-tool.command = "python"
http-inline = { url = "https://http-inline.example.com" }

[other_table]
command = "ignored"
"#;

    let owner_stdio = parse_codex_owner_stdio_servers(owner_toml);
    assert!(owner_stdio.contains("github"));
    assert!(owner_stdio.contains("local-db"));
    assert!(owner_stdio.contains("inline-tool"));
    assert!(owner_stdio.contains("dotted-tool"));
    assert!(
        !owner_stdio.contains("docs"),
        "owner HTTP server must not be treated as stdio conflict"
    );
    assert!(!owner_stdio.contains("http-inline"));
    assert!(!owner_stdio.contains("other_table"));

    let mut headers = BTreeMap::new();
    headers.insert("Authorization".to_string(), "Bearer gh-secret".to_string());
    let mut env = BTreeMap::new();
    env.insert("PG_URL".to_string(), "postgres://ro".to_string());

    let servers = vec![
        // Collides with owner stdio `github` -> MUST be skipped with conflict warning!
        ResolvedBotMcpServer {
            name: "github".to_string(),
            transport: BotMcpTransport::Http,
            url: Some("https://mcp.github.example/mcp".to_string()),
            headers: headers.clone(),
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
        },
        // Non-conflicting HTTP server -> injected
        ResolvedBotMcpServer {
            name: "context7".to_string(),
            transport: BotMcpTransport::Http,
            url: Some("https://mcp.context7.com/mcp".to_string()),
            headers,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
        },
        // Stdio server -> injected
        ResolvedBotMcpServer {
            name: "postgres-ro".to_string(),
            transport: BotMcpTransport::Stdio,
            url: None,
            headers: BTreeMap::new(),
            command: Some("npx".to_string()),
            args: vec!["-y".to_string(), "@mcp/postgres".to_string()],
            env,
        },
    ];

    let result = build_codex_mcp_config(&servers, &owner_stdio);
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].server_name, "github");
    assert!(result.conflicts[0].reason.contains("github"));

    assert!(!result.config.contains_key("mcp_servers.github.url"));
    assert!(!result.config.contains_key("mcp_servers.github.http_headers"));

    assert_eq!(
        result.config.get("mcp_servers.context7.url"),
        Some(&serde_json::json!("https://mcp.context7.com/mcp"))
    );
    assert_eq!(
        result.config.get("mcp_servers.context7.http_headers"),
        Some(&serde_json::json!({ "Authorization": "Bearer gh-secret" }))
    );
    assert_eq!(
        result.config.get("mcp_servers.postgres-ro.command"),
        Some(&serde_json::json!("npx"))
    );
    assert_eq!(
        result.config.get("mcp_servers.postgres-ro.args"),
        Some(&serde_json::json!(["-y", "@mcp/postgres"]))
    );
    assert_eq!(
        result.config.get("mcp_servers.postgres-ro.env"),
        Some(&serde_json::json!({ "PG_URL": "postgres://ro" }))
    );
    assert_eq!(result.injected_servers, vec!["context7", "postgres-ro"]);
}

#[test]
fn pi_payload_serializes_resolved_servers_and_omits_when_empty() {
    assert_eq!(build_pi_mcp_env_payload(&[]).expect("empty payload"), None);

    let mut headers = BTreeMap::new();
    headers.insert("X-Api-Key".to_string(), "secret-pi-key".to_string());
    let servers = vec![ResolvedBotMcpServer {
        name: "context7".to_string(),
        transport: BotMcpTransport::Http,
        url: Some("https://mcp.context7.com/mcp".to_string()),
        headers,
        command: None,
        args: Vec::new(),
        env: BTreeMap::new(),
    }];

    let raw = build_pi_mcp_env_payload(&servers)
        .expect("serialize payload")
        .expect("non-empty payload");
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid json");
    assert_eq!(parsed["version"], BOT_TOOLS_VERSION);
    assert_eq!(parsed["servers"][0]["name"], "context7");
    assert_eq!(parsed["servers"][0]["transport"], "http");
    assert_eq!(parsed["servers"][0]["headers"]["X-Api-Key"], "secret-pi-key");
}

#[test]
fn summary_never_leaks_plaintext_secrets_or_url_passwords() {
    let data_dir = temp_dir("summary-no-leak");
    let bot_home = data_dir.join("bots").join("bot-home");
    fs::create_dir_all(&bot_home).expect("create bot home");

    let mut header_secrets = BTreeMap::new();
    header_secrets.insert(
        "Authorization".to_string(),
        "Bearer ULTRA_SECRET_TOKEN_XYZ".to_string(),
    );
    header_secrets.insert("X-Custom".to_string(), "ANOTHER_SECRET_999".to_string());
    write_secret_map(&data_dir, "bot_sec", "cred_01", &header_secrets)
        .expect("write header secrets");

    let mut env_secrets = BTreeMap::new();
    env_secrets.insert(
        "PG_PASSWORD".to_string(),
        "SUPER_PRIVATE_DB_PASS".to_string(),
    );
    write_secret_map(&data_dir, "bot_sec", "cred_02", &env_secrets)
        .expect("write env secrets");

    let tools_file = BotToolsFile {
        servers: vec![
            sample_http_server("context7", "https://user:inline_pw@mcp.context7.com/mcp"),
            sample_stdio_server("postgres-ro", "npx", &["-y", "@mcp/pg"]),
        ],
        ..Default::default()
    };
    save_bot_tools(&bot_home, &tools_file).expect("save tools");

    let summaries = summarize_bot_tools(&data_dir, "bot_sec", &bot_home).expect("summarize");
    let serialized = serde_json::to_string(&summaries).expect("serialize summaries");

    assert!(
        !serialized.contains("ULTRA_SECRET_TOKEN_XYZ"),
        "summary leaked bearer token: {serialized}"
    );
    assert!(
        !serialized.contains("ANOTHER_SECRET_999"),
        "summary leaked custom header secret: {serialized}"
    );
    assert!(
        !serialized.contains("SUPER_PRIVATE_DB_PASS"),
        "summary leaked env secret: {serialized}"
    );
    assert!(
        !serialized.contains("inline_pw"),
        "summary leaked URL userinfo password: {serialized}"
    );

    assert_eq!(
        summaries[0].header_names,
        vec!["Authorization".to_string(), "X-Custom".to_string()]
    );
    assert_eq!(
        summaries[0].url.as_deref(),
        Some("https://***@mcp.context7.com/mcp")
    );
    assert!(summaries[0].has_credentials);
    assert_eq!(
        summaries[1].env_names,
        vec!["PG_PASSWORD".to_string(), "PG_URL".to_string()]
    );

    // Resolved servers still decrypt the real secrets for per-session injection.
    let (resolved, warnings) = resolve_enabled_servers(&data_dir, "bot_sec", &bot_home);
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
    assert_eq!(resolved.len(), 2);
    assert_eq!(
        resolved[0].headers.get("Authorization").map(String::as_str),
        Some("Bearer ULTRA_SECRET_TOKEN_XYZ")
    );
    // Debug formatting on ResolvedBotMcpServer must also redact secret values.
    let dbg_str = format!("{:?}", resolved[0]);
    assert!(!dbg_str.contains("ULTRA_SECRET_TOKEN_XYZ"));

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn connectivity_probe_handles_stdio_and_http_cases() {
    let stdio = sample_stdio_server("my-stdio", "fake-bin", &[]);
    let ok_res = test_mcp_server_connectivity_with(
        &stdio,
        None,
        |cmd| Some(format!("/usr/bin/{cmd}")),
        |_, _| unreachable!(),
    );
    assert!(ok_res.ok);
    assert_eq!(ok_res.resolved_command.as_deref(), Some("/usr/bin/fake-bin"));

    let missing_res =
        test_mcp_server_connectivity_with(&stdio, None, |_| None, |_, _| unreachable!());
    assert!(!missing_res.ok);
    assert!(missing_res.message.contains("not found"));

    let http = sample_http_server("my-http", "https://mcp.example.com/mcp");
    // 405 Method Not Allowed is common for POST-only MCP endpoints on HEAD probes -> ok.
    let res_405 = test_mcp_server_connectivity_with(
        &http,
        None,
        |_| unreachable!(),
        |_, _| Ok(405),
    );
    assert!(res_405.ok);
    assert_eq!(res_405.http_status, Some(405));

    // 401 Unauthorized -> not ok.
    let res_401 = test_mcp_server_connectivity_with(
        &http,
        None,
        |_| unreachable!(),
        |_, _| Ok(401),
    );
    assert!(!res_401.ok);
    assert_eq!(res_401.http_status, Some(401));
}

#[test]
fn connectivity_probe_real_loopback_http_server() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    });

    let server = sample_http_server("loopback-mcp", &format!("http://{addr}/mcp"));
    let res = test_mcp_server_connectivity(&server, None);
    let _ = handle.join();

    assert!(res.ok, "expected loopback HTTP 405 probe to succeed: {res:?}");
    assert_eq!(res.http_status, Some(405));
}

#[test]
fn tools_json_preserves_unrecognized_future_server_records() {
    let bot_home = temp_dir("tools-forward-compat");
    let raw = serde_json::json!({
        "version": 2,
        "futureFlag": true,
        "servers": [
            {
                "name": "context7",
                "transport": "http",
                "url": "https://mcp.context7.com/mcp"
            },
            {
                "name": "future-ws",
                "transport": "websocket_v2",
                "endpoint": "wss://future.example/mcp"
            }
        ]
    });
    fs::write(
        tools_file_path(&bot_home),
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .expect("write future tools.json");

    let loaded = load_bot_tools(&bot_home);
    assert_eq!(loaded.version, 2);
    assert_eq!(loaded.servers.len(), 1);
    assert_eq!(loaded.servers[0].name, "context7");
    assert_eq!(loaded.preserved_servers.len(), 1);

    save_bot_tools(&bot_home, &loaded).expect("round-trip save");
    let persisted: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(tools_file_path(&bot_home)).unwrap())
            .expect("read back json");
    assert_eq!(persisted["version"], 2);
    assert_eq!(persisted["futureFlag"], true);
    assert_eq!(persisted["servers"].as_array().unwrap().len(), 2);
    assert_eq!(persisted["servers"][1]["transport"], "websocket_v2");

    let _ = fs::remove_dir_all(&bot_home);
}

#[test]
fn resolve_enabled_servers_skips_disabled_and_warns_on_missing_credentials() {
    let data_dir = temp_dir("resolve-degrade");
    let bot_home = data_dir.join("bots").join("bot-home");
    fs::create_dir_all(&bot_home).expect("create bot home");

    let mut disabled = sample_http_server("disabled-srv", "https://disabled.example/mcp");
    disabled.enabled = false;
    let active_missing_cred = sample_http_server("active-srv", "https://active.example/mcp");

    let file = BotToolsFile {
        servers: vec![disabled, active_missing_cred],
        ..Default::default()
    };
    save_bot_tools(&bot_home, &file).expect("save tools");

    let (resolved, warnings) = resolve_enabled_servers(&data_dir, "bot_deg", &bot_home);
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].name, "active-srv");
    assert!(resolved[0].headers.is_empty());
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("missing credential"));

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn discover_local_mcp_servers_reads_claude_and_codex_without_leaking_secrets() {
    let home = temp_dir("local-mcp-discover");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();

    fs::write(
        home.join(".claude.json"),
        r#"{
          "mcpServers": {
            "linear": {
              "type": "http",
              "url": "https://mcp.linear.app/mcp",
              "headers": {
                "Authorization": "Bearer super-secret-claude-token",
                "X-Team": "eng"
              }
            },
            "local-db": {
              "command": "npx",
              "args": ["-y", "@modelcontextprotocol/server-postgres"],
              "env": {
                "PGPASSWORD": "super-secret-pg-password"
              }
            }
          }
        }"#,
    )
    .unwrap();

    // Corrupt .claude/settings.json must be gracefully skipped without aborting discovery.
    fs::write(home.join(".claude").join("settings.json"), "{ invalid json").unwrap();

    fs::write(
        home.join(".codex").join("config.toml"),
        r#"
[mcp_servers.context7]
url = "https://mcp.context7.com/mcp"
http_headers = { X-Api-Key = "super-secret-codex-key" }

[mcp_servers.fs]
command = "node"
args = ["server.js", "--stdio"]
[mcp_servers.fs.env]
API_SECRET = "super-secret-codex-env"
"#,
    )
    .unwrap();

    let candidates = discover_local_mcp_servers_from_home(&home);
    assert_eq!(candidates.len(), 4);

    let linear = candidates
        .iter()
        .find(|c| c.name == "linear" && c.source_app == "claude")
        .unwrap();
    assert_eq!(linear.transport, BotMcpTransport::Http);
    assert_eq!(linear.url.as_deref(), Some("https://mcp.linear.app/mcp"));
    assert_eq!(
        linear.header_names,
        vec!["Authorization".to_string(), "X-Team".to_string()]
    );

    let local_db = candidates
        .iter()
        .find(|c| c.name == "local-db" && c.source_app == "claude")
        .unwrap();
    assert_eq!(local_db.transport, BotMcpTransport::Stdio);
    assert_eq!(local_db.command.as_deref(), Some("npx"));
    assert_eq!(local_db.env_names, vec!["PGPASSWORD".to_string()]);

    let context7 = candidates
        .iter()
        .find(|c| c.name == "context7" && c.source_app == "codex")
        .unwrap();
    assert_eq!(context7.transport, BotMcpTransport::Http);
    assert_eq!(context7.header_names, vec!["X-Api-Key".to_string()]);

    let fs_srv = candidates
        .iter()
        .find(|c| c.name == "fs" && c.source_app == "codex")
        .unwrap();
    assert_eq!(fs_srv.transport, BotMcpTransport::Stdio);
    assert_eq!(fs_srv.command.as_deref(), Some("node"));
    assert_eq!(fs_srv.args, vec!["server.js".to_string(), "--stdio".to_string()]);
    assert_eq!(fs_srv.env_names, vec!["API_SECRET".to_string()]);

    // Verify NO plaintext secret value ever appears anywhere in serialized output.
    let serialized = serde_json::to_string(&candidates).unwrap();
    assert!(!serialized.contains("super-secret-claude-token"));
    assert!(!serialized.contains("super-secret-pg-password"));
    assert!(!serialized.contains("super-secret-codex-key"));
    assert!(!serialized.contains("super-secret-codex-env"));
    assert!(!serialized.contains("eng"));

    let _ = fs::remove_dir_all(&home);
}
