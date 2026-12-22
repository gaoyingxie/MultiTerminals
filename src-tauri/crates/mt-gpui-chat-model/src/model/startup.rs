//! Startup card facts for an empty, connected chat session.
//!
//! Port of 0.9.9 `ChatView.showStartupCard`: the terminal banner's setup
//! summary asked by a chat. The card carries the agent name and CLI version
//! (`agent_status`), the loaded resources (`pi_resources`, falling back to the
//! `get_commands` catalog), the working directory and Pi's update notices.

use crate::model::resources::{
    resource_sections, update_boxes_for_version, LoadedResources, PiUpdates, ResourceGroup,
    UpdateBox,
};
use crate::model::rpc::resource_groups as command_resource_groups;
use crate::model::types::ChatCommand;

pub const STARTUP_HINT_CONNECTED: &str =
    "This session has no messages yet; send one to start.";
pub const STARTUP_HINT_RESUMED: &str =
    "This session has no messages yet; send one to continue.";
pub const STARTUP_KEYS: &str =
    "Enter to send · Shift+Enter for a new line · / for commands · @ for files · Esc to stop this turn";
pub const PI_STARTUP_NOTE: &str =
    "Pi can explain its own features and docs — ask how to use or extend it.";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartupCard {
    pub agent_name: String,
    pub version: String,
    pub model: Option<String>,
    pub cwd: String,
    pub groups: Vec<ResourceGroup>,
    pub updates: Vec<UpdateBox>,
    pub is_pi: bool,
}

impl StartupCard {
    /// `Pi v1.5.2 ready`, or `Pi ready` before the CLI probe answers.
    pub fn title(&self) -> String {
        let version = self.version.trim().trim_start_matches(['v', 'V']);
        if version.is_empty() {
            format!("{} ready", self.agent_name.trim())
        } else {
            format!("{} v{version} ready", self.agent_name.trim())
        }
    }

    /// `Context 1 · Skills 10 · Prompts 1 · Extensions 16`; `None` when empty.
    pub fn groups_summary(&self) -> Option<String> {
        if self.groups.is_empty() {
            return None;
        }
        Some(
            self.groups
                .iter()
                .map(|group| format!("{} {}", group.title, group.names.len()))
                .collect::<Vec<_>>()
                .join(" · "),
        )
    }
}

/// The resource rows for the startup card: pi's own loader answer wins, the
/// command catalog is the fallback until it lands (and for installs it cannot
/// probe). Claude and Codex never show a loaded-resource list.
pub fn startup_resource_groups(
    resources: Option<&LoadedResources>,
    commands: &[ChatCommand],
) -> Vec<ResourceGroup> {
    if let Some(resources) = resources {
        return resource_sections(resources);
    }
    command_resource_groups(commands)
        .into_iter()
        .map(|group| ResourceGroup {
            title: group.title,
            names: group.names,
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn build_startup_card(
    agent_name: impl Into<String>,
    version: impl Into<String>,
    model: Option<String>,
    cwd: impl Into<String>,
    is_pi: bool,
    resources: Option<&LoadedResources>,
    commands: &[ChatCommand],
    updates: Option<&PiUpdates>,
) -> StartupCard {
    let version = version.into();
    let model = model
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    StartupCard {
        agent_name: agent_name.into(),
        version: version.trim().trim_start_matches(['v', 'V']).to_string(),
        model,
        cwd: cwd.into(),
        groups: if is_pi {
            startup_resource_groups(resources, commands)
        } else {
            Vec::new()
        },
        updates: if is_pi {
            update_boxes_for_version(updates, Some(version.as_str()))
        } else {
            Vec::new()
        },
        is_pi,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn command(name: &str, source: &str) -> ChatCommand {
        ChatCommand {
            name: name.into(),
            description: String::new(),
            source: source.into(),
            argument_hint: None,
        }
    }

    fn resources() -> LoadedResources {
        LoadedResources::from_value(&json!({
            "cwd": "/work/repo",
            "home": "/home/me",
            "context": ["/work/repo/AGENTS.md"],
            "skills": ["review"],
            "prompts": ["release"],
            "extensions": [{
                "path": "/home/me/.pi/agent/extensions/git-rewind.ts",
                "source": "local"
            }],
            "mcpServers": [{ "name": "docs" }]
        }))
    }

    #[test]
    fn title_carries_the_cli_version_when_known() {
        let mut card = StartupCard {
            agent_name: "Pi".into(),
            version: "1.5.2".into(),
            ..Default::default()
        };
        assert_eq!(card.title(), "Pi v1.5.2 ready");
        card.version = "v0.9.1".into();
        assert_eq!(card.title(), "Pi v0.9.1 ready");
        card.version.clear();
        assert_eq!(card.title(), "Pi ready");
    }

    #[test]
    fn resource_groups_prefer_the_loader_and_fall_back_to_commands() {
        let loaded = resources();
        let groups = startup_resource_groups(
            Some(&loaded),
            &[command("skill:review", "skill")],
        );
        assert_eq!(
            groups,
            vec![
                ResourceGroup {
                    title: "Context".into(),
                    names: vec!["AGENTS.md".into()]
                },
                ResourceGroup {
                    title: "Skills".into(),
                    names: vec!["review".into()]
                },
                ResourceGroup {
                    title: "Prompts".into(),
                    names: vec!["/release".into()]
                },
                ResourceGroup {
                    title: "Extensions".into(),
                    names: vec!["git-rewind.ts".into()]
                },
                ResourceGroup {
                    title: "MCP".into(),
                    names: vec!["docs".into()]
                },
            ]
        );

        let fallback = startup_resource_groups(
            None,
            &[
                command("skill:review", "skill"),
                command("prompt:release", "prompt"),
                command("lint", "extension"),
                command("model", "builtin"),
            ],
        );
        assert_eq!(
            fallback,
            vec![
                ResourceGroup {
                    title: "Skill".into(),
                    names: vec!["review".into()]
                },
                ResourceGroup {
                    title: "Prompt".into(),
                    names: vec!["release".into()]
                },
                ResourceGroup {
                    title: "Extension command".into(),
                    names: vec!["lint".into()]
                },
            ]
        );
    }

    #[test]
    fn summary_lists_group_counts_and_empty_groups_are_omitted() {
        let card = build_startup_card(
            "Pi",
            "1.5.2",
            Some("DeepSeek Flash".into()),
            "/work/repo",
            true,
            Some(&resources()),
            &[],
            None,
        );
        assert_eq!(
            card.groups_summary().as_deref(),
            Some("Context 1 · Skills 1 · Prompts 1 · Extensions 1 · MCP 1")
        );
        assert_eq!(card.model.as_deref(), Some("DeepSeek Flash"));
        assert!(StartupCard::default().groups_summary().is_none());
    }

    #[test]
    fn claude_and_codex_have_no_resource_list_or_pi_update_boxes() {
        let updates = PiUpdates::from_value(&json!({
            "version": "1.5.2",
            "latest": "1.6.0",
            "packages": [{ "name": "pi-goal-x" }]
        }));
        let card = build_startup_card(
            "Claude",
            "2.1.322",
            None,
            "/work/repo",
            false,
            Some(&resources()),
            &[command("skill:review", "skill")],
            Some(&updates),
        );
        assert!(card.groups.is_empty());
        assert!(card.updates.is_empty());
        assert_eq!(card.title(), "Claude v2.1.322 ready");
    }

    #[test]
    fn update_boxes_match_the_installed_version() {
        let updates = PiUpdates::from_value(&json!({
            "version": "1.5.2",
            "latest": "1.6.0",
            "packages": [{ "name": "pi-goal-x" }]
        }));
        let matching = build_startup_card(
            "Pi",
            "1.5.2",
            None,
            "/work/repo",
            true,
            None,
            &[],
            Some(&updates),
        );
        assert_eq!(matching.updates.len(), 2);
        assert_eq!(matching.updates[0].title, "Update Available");
        assert_eq!(
            matching.updates[0].before,
            "New version 1.6.0 is available. Run"
        );
        assert_eq!(matching.updates[0].command, "pi update");
        assert_eq!(matching.updates[1].title, "Package Updates Available");

        let stale = build_startup_card(
            "Pi",
            "1.6.0",
            None,
            "/work/repo",
            true,
            None,
            &[],
            Some(&updates),
        );
        assert!(stale.updates.is_empty());
    }
}
