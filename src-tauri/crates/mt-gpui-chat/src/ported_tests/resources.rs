//! Ported from `tests/test-chat-resources.ts`.

use serde_json::json;

use crate::model::resources::{
    context_label, extension_labels, resource_sections, update_boxes, LoadedExtension,
    LoadedResources, PackageUpdate, PiUpdates,
};

const HOME: &str = r"C:\Users\me";
const AGENT_DIR: &str = r"C:\Users\me\.pi\agent";

fn packaged(name: &str, file: &str) -> LoadedExtension {
    LoadedExtension {
        path: format!(r"{HOME}\.pi\agent\npm\node_modules\{name}\extensions\{file}"),
        source: format!("npm:{name}"),
        base_dir: Some(format!(r"{HOME}\.pi\agent\npm\node_modules\{name}")),
    }
}

#[test]
fn extension_labels_for_packages_and_local_disambiguation() {
    let pkg_labels = extension_labels(
        &[
            packaged("pi-goal-x", "goal.ts"),
            packaged("pi-context-view", "src/index.ts"),
            packaged("@ssk_dev/pi-docs-slim", "remove-pi-docs.ts"),
        ],
        HOME,
    );
    assert_eq!(pkg_labels[0], "pi-goal-x:goal.ts");
    assert_eq!(pkg_labels[1], "pi-context-view:src");
    assert_eq!(pkg_labels[2], "@ssk_dev/pi-docs-slim:remove-pi-docs.ts");

    let local_labels = extension_labels(
        &[
            LoadedExtension {
                path: format!(r"{AGENT_DIR}\git-rewind.ts"),
                source: "auto".into(),
                base_dir: Some(AGENT_DIR.into()),
            },
            LoadedExtension {
                path: format!(r"{AGENT_DIR}\output-tps.ts"),
                source: "auto".into(),
                base_dir: Some(AGENT_DIR.into()),
            },
        ],
        HOME,
    );
    assert_eq!(local_labels, vec!["git-rewind.ts", "output-tps.ts"]);

    let dup_labels = extension_labels(
        &[
            LoadedExtension {
                path: format!(r"{AGENT_DIR}\a\repeat.ts"),
                source: "auto".into(),
                base_dir: Some(AGENT_DIR.into()),
            },
            LoadedExtension {
                path: format!(r"{AGENT_DIR}\b\repeat.ts"),
                source: "auto".into(),
                base_dir: Some(AGENT_DIR.into()),
            },
        ],
        HOME,
    );
    assert_eq!(dup_labels, vec!["a/repeat.ts", "b/repeat.ts"]);

    let lone = extension_labels(
        &[LoadedExtension {
            path: format!(r"{AGENT_DIR}\tools\repeat.ts"),
            source: "auto".into(),
            base_dir: Some(AGENT_DIR.into()),
        }],
        HOME,
    );
    assert_eq!(lone, vec!["repeat.ts"]);
}

#[test]
fn context_labels_and_resource_sections_with_mcp_row() {
    assert_eq!(
        context_label(r"C:\Users\alice\projects\app\docs\agent.md", r"C:\Users\alice\projects\app", HOME),
        "docs/agent.md"
    );
    assert_eq!(
        context_label(&format!(r"{AGENT_DIR}\AGENTS.md"), r"C:\Users\alice\projects\app", HOME),
        r"~\.pi\agent\AGENTS.md"
    );
    assert_eq!(
        context_label(r"D:\shared\AGENTS.md", r"C:\Users\alice\projects\app", HOME),
        r"D:\shared\AGENTS.md"
    );

    let groups = resource_sections(&LoadedResources {
        cwd: r"C:\Users\alice\projects\app".into(),
        home: HOME.into(),
        context: vec![
            format!(r"{AGENT_DIR}\AGENTS.md"),
            r"C:\Users\alice\projects\app\docs\agent.md".into(),
        ],
        skills: vec!["logtail-log-query".into(), "agent-browser".into()],
        prompts: vec!["quiet".into()],
        extensions: vec![LoadedExtension {
            path: format!(r"{AGENT_DIR}\git-rewind.ts"),
            source: "auto".into(),
            base_dir: Some(AGENT_DIR.into()),
        }],
        mcp_servers: vec![],
    });
    assert_eq!(
        groups.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(),
        vec!["Context", "Skills", "Prompts", "Extensions"]
    );
    assert_eq!(groups[0].names, vec![r"~\.pi\agent\AGENTS.md", "docs/agent.md"]);
    assert_eq!(groups[1].names, vec!["agent-browser", "logtail-log-query"]);
    assert_eq!(groups[2].names, vec!["/quiet"]);

    // Empty groups are dropped.
    let sparse = resource_sections(&LoadedResources {
        cwd: r"G:\app".into(),
        home: HOME.into(),
        skills: vec!["x".into()],
        ..Default::default()
    });
    assert_eq!(sparse.len(), 1);
    assert_eq!(sparse[0].title, "Skills");

    // Configured MCP servers appear sorted after the four standard rows.
    let with_mcp = LoadedResources::from_value(&json!({
        "cwd": r"G:\app",
        "home": HOME,
        "context": [],
        "skills": ["agent-browser"],
        "prompts": [],
        "extensions": [],
        "mcpServers": [
            { "name": "vs-debug", "transport": "stdio", "scope": "global", "description": "Visual Studio" },
            { "name": "github", "transport": "http" }
        ]
    }));
    let mcp_groups = resource_sections(&with_mcp);
    assert_eq!(
        mcp_groups.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(),
        vec!["Skills", "MCP"]
    );
    assert_eq!(mcp_groups[1].names, vec!["github", "vs-debug"]);

    // Older probe without mcpServers or with empty mcpServers has no MCP row.
    let without_field = resource_sections(&LoadedResources::from_value(&json!({
        "cwd": r"G:\app",
        "home": HOME,
        "skills": ["x"]
    })));
    assert!(!without_field.iter().any(|g| g.title == "MCP"));
    let empty_mcp = resource_sections(&LoadedResources::from_value(&json!({
        "cwd": r"G:\app",
        "home": HOME,
        "skills": ["x"],
        "mcpServers": []
    })));
    assert_eq!(empty_mcp.len(), 1);
    assert!(!empty_mcp.iter().any(|g| g.title == "MCP"));
}

#[test]
fn update_boxes_match_pi_terminal_wording_and_silence_rules() {
    let boxes = update_boxes(Some(&PiUpdates {
        version: "1.5.2".into(),
        latest: Some("1.6.0".into()),
        packages: vec![
            PackageUpdate {
                name: "pi-goal-x".into(),
                kind: "npm".into(),
                scope: "user".into(),
            },
            PackageUpdate {
                name: "@ssk_dev/pi-subagents-lean".into(),
                kind: "npm".into(),
                scope: "user".into(),
            },
        ],
    }));
    assert_eq!(
        boxes.iter().map(|b| b.title.as_str()).collect::<Vec<_>>(),
        vec!["Update Available", "Package Updates Available"]
    );
    assert_eq!(boxes[0].before, "New version 1.6.0 is available. Run");
    assert_eq!(boxes[0].command, "pi update");
    assert_eq!(boxes[0].link, "https://pi.dev/changelog");
    assert_eq!(boxes[1].command, "pi update --extensions");
    assert_eq!(
        boxes[1].items,
        vec!["pi-goal-x", "@ssk_dev/pi-subagents-lean"]
    );
    assert_eq!(boxes[1].link, "");

    assert!(update_boxes(None).is_empty());
    assert!(update_boxes(Some(&PiUpdates {
        version: "1.6.0".into(),
        latest: None,
        packages: vec![],
    }))
    .is_empty());

    let packages_only = update_boxes(Some(&PiUpdates {
        version: "1.6.0".into(),
        latest: None,
        packages: vec![PackageUpdate {
            name: "x".into(),
            kind: "git".into(),
            scope: "project".into(),
        }],
    }));
    assert_eq!(packages_only.len(), 1);
    assert_eq!(packages_only[0].title, "Package Updates Available");
}
