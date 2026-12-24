//! Context menus for terminal tabs, projects, workspaces and the new-terminal
//! picker. Row data comes from `mt-gpui-shell::menu` where the model exists
//! (`terminal_context_menu`); the remaining menus and the id -> action mapping
//! live here so they can be unit-tested without a window.

use mt_gpui_shell::menu::{self, MenuItem};
use mt_gpui_shell::shortcuts::ShellAction;
use mt_gpui_terminal::link_panel::{file_link_rows_for, LinkOpenEditor, LinkPanelRow};

use crate::app::AgentEntry;

/// A shell detected on this machine, shaped for the + menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellEntry {
    pub path: String,
    pub label: String,
}

/// A program that can open the project folder ("Open locally" submenu).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenerEntry {
    pub id: String,
    pub label: String,
}

/// What a context menu is attached to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextTarget {
    TerminalTab {
        session_id: String,
        in_layout: bool,
        has_chat: bool,
        chat_is_open: bool,
        has_view: bool,
        has_others: bool,
    },
    Project {
        project_id: String,
        path: String,
        collapsed: bool,
        shells: Vec<ShellEntry>,
        agents: Vec<AgentEntry>,
        openers: Vec<OpenerEntry>,
        workflows: bool,
    },
    Workspace {
        workspace_id: String,
        collapsed: bool,
    },
    NewTerminal {
        project_id: Option<String>,
        pane_anchor: Option<String>,
        shells: Vec<ShellEntry>,
        agents: Vec<AgentEntry>,
    },
    /// The × on a terminal in a split: ask Close terminal vs Leave the split.
    SessionClose {
        session_id: String,
    },
    /// Chat file link popup: old link panel rows anchored at the click.
    ChatFileLink {
        path: String,
        line: Option<i64>,
        column: Option<i64>,
        is_directory: bool,
        missing: bool,
        editors: Vec<LinkOpenEditor>,
        reviewer_enabled: bool,
    },
}

/// What picking a context-menu row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextAction {
    SplitRight,
    SplitDown,
    ToggleChat,
    ContinueInNewSession(String),
    CloseSession(String),
    CloseOtherSessions(String),
    LeaveSplit(String),
    CopySelection,
    PasteSelection,
    SelectAll,
    StartTerminal {
        project_id: Option<String>,
        pane_anchor: Option<String>,
        shell: Option<String>,
        command: Option<String>,
        title_base: Option<String>,
    },
    OpenProjectWith {
        project_id: String,
        path: String,
        opener_id: String,
    },
    RenameProject(String),
    EditProjectPath(String),
    RemoveProject(String),
    HandToBot(String),
    RunWorkflow(String),
    ChatFileOpen {
        path: String,
        line: Option<i64>,
        column: Option<i64>,
        opener_id: Option<String>,
        force_default: bool,
    },
    ChatFileReveal(String),
    ChatFileCopyPath(String),
    AddProjectToWorkspace(String),
    RenameWorkspace(String),
    RemoveWorkspace(String),
    ToggleWorkspace(String),
}

/// A plain action row. `MenuItem::base` is crate-private in the shell model, so
/// context rows use an empty read-out and are treated as clickable by the
/// context menu's own action map.
fn action_row(id: &str, label: &str) -> MenuItem {
    MenuItem::readout(id, label, "")
}

/// Right-click menu for a terminal session (tab chip or sidebar row). Starts
/// from the shell model's `terminal_context_menu` and adds the clipboard rows
/// the GPUI terminal supports.
pub fn terminal_items(
    session_id: &str,
    in_layout: bool,
    has_chat: bool,
    chat_is_open: bool,
    has_view: bool,
    has_others: bool,
) -> Vec<MenuItem> {
    let _ = session_id;
    let mut items = menu::terminal_context_menu(in_layout, has_chat, chat_is_open, has_view, has_others);
    items.push(action_row("ctx.copy", "Copy").group_start());
    items.push(action_row("ctx.paste", "Paste"));
    items.push(action_row("ctx.select-all", "Select all"));
    items
}

/// Rows shared by the project "New terminal" submenu and the + start menu.
fn start_rows(
    shells: &[ShellEntry],
    agents: &[AgentEntry],
    id_prefix: &str,
    hint_first: Option<&str>,
) -> Vec<MenuItem> {
    let mut rows = Vec::new();
    for (index, shell) in shells.iter().enumerate() {
        let mut row = action_row(
            &format!("{id_prefix}shell:{}", shell.path),
            &shell.label,
        );
        if index == 0 {
            if let Some(hint) = hint_first {
                row.value = Some(hint.to_string());
            }
        }
        rows.push(row);
    }
    for (index, agent) in agents.iter().enumerate() {
        let mut row = action_row(
            &format!("{id_prefix}agent:{}", agent.command),
            &agent.label,
        );
        if index == 0 && !shells.is_empty() {
            row = row.group_start();
        }
        rows.push(row);
    }
    rows
}

/// The + menu: every detected shell (default first), then installed agents.
pub fn new_terminal_items(shells: &[ShellEntry], agents: &[AgentEntry]) -> Vec<MenuItem> {
    start_rows(shells, agents, "start.", Some("Ctrl+T"))
}

/// Project row right-click menu matching `openProjectMenu` in 0.9.9.
pub fn project_items(
    project_id: &str,
    shells: &[ShellEntry],
    agents: &[AgentEntry],
    openers: &[OpenerEntry],
    workflows: bool,
) -> Vec<MenuItem> {
    let mut items = Vec::new();
    let starts = start_rows(shells, agents, "project.new.", None);
    if !starts.is_empty() {
        items.push(MenuItem::submenu("project.new", "New terminal", starts));
    }
    if !openers.is_empty() {
        let rows = openers
            .iter()
            .map(|opener| {
                action_row(
                    &format!("project.open:{}", opener.id),
                    opener.label.as_str(),
                )
            })
            .collect();
        items.push(MenuItem::submenu("project.open", "Open locally", rows));
    }
    let _ = project_id;
    items.push(action_row("project.hand-to-bot", "Hand to Bot…"));
    if workflows {
        items.push(action_row("project.run-workflow", "Run Workflow…"));
    }
    items.push(action_row("project.rename", "Rename…"));
    items.push(action_row("project.edit-path", "Edit path…"));
    items.push(action_row("project.remove", "Remove from workspace").group_start());
    items
}

/// Workspace group right-click menu.
pub fn workspace_items(collapsed: bool) -> Vec<MenuItem> {
    vec![
        action_row("ws.add-project", "Add project"),
        action_row("ws.rename", "Rename…"),
        action_row(
            "ws.toggle",
            if collapsed { "Expand" } else { "Collapse" },
        ),
        action_row("ws.remove", "Remove workspace").group_start(),
    ]
}
fn link_row_item(row: &LinkPanelRow) -> MenuItem {
    if row.submenu.is_empty() {
        let mut item = action_row(&row.id, &row.label);
        item.value = row.hint.clone();
        item
    } else {
        MenuItem::submenu(
            &row.id,
            &row.label,
            row.submenu.iter().map(link_row_item).collect(),
        )
    }
}

/// Build the items for a target.
pub fn items_for(target: &ContextTarget) -> Vec<MenuItem> {
    match target {
        ContextTarget::TerminalTab {
            session_id,
            in_layout,
            has_chat,
            chat_is_open,
            has_view,
            has_others,
        } => terminal_items(session_id, *in_layout, *has_chat, *chat_is_open, *has_view, *has_others),
        ContextTarget::Project {
            project_id,
            shells,
            agents,
            openers,
            workflows,
            ..
        } => project_items(project_id, shells, agents, openers, *workflows),
        ContextTarget::Workspace { collapsed, .. } => workspace_items(*collapsed),
        ContextTarget::SessionClose { .. } => vec![
            action_row("close:terminal", "Close terminal"),
            action_row("close:leave-split", "Leave the split"),
        ],
        ContextTarget::NewTerminal { shells, agents, .. } => {
            new_terminal_items(shells, agents)
        }
        ContextTarget::ChatFileLink {
            path,
            line,
            column,
            is_directory,
            missing,
            editors,
            reviewer_enabled,
        } => {
            let reviewer = *reviewer_enabled
                && !*missing
                && !*is_directory
                && mt_plugin_pptx_reviewer::is_supported_extension(std::path::Path::new(path));
            file_link_rows_for(*is_directory, *missing, editors, *line, *column, reviewer)
                .iter()
                .map(link_row_item)
                .collect()
        }
    }
}

/// Resolve the action of a row id for the given target.
pub fn action_for(target: &ContextTarget, id: &str) -> Option<ContextAction> {
    match target {
        ContextTarget::TerminalTab { session_id, .. } => match id {
            "tab.split-right" => Some(ContextAction::SplitRight),
            "tab.split-down" => Some(ContextAction::SplitDown),
            "tab.chat" => Some(ContextAction::ToggleChat),
            "tab.handoff" => Some(ContextAction::ContinueInNewSession(session_id.clone())),
            "tab.close" => Some(ContextAction::CloseSession(session_id.clone())),
            "tab.close-others" => Some(ContextAction::CloseOtherSessions(session_id.clone())),
            "ctx.copy" => Some(ContextAction::CopySelection),
            "ctx.paste" => Some(ContextAction::PasteSelection),
            "ctx.select-all" => Some(ContextAction::SelectAll),
            _ => None,
        },
        ContextTarget::SessionClose { session_id } => match id {
            "close:terminal" => Some(ContextAction::CloseSession(session_id.clone())),
            "close:leave-split" => Some(ContextAction::LeaveSplit(session_id.clone())),
            _ => None,
        },
        ContextTarget::Project {
            project_id,
            path,
            shells,
            agents,
            ..
        } => {
            if let Some(rest) = id.strip_prefix("project.new.shell:") {
                shells
                    .iter()
                    .find(|shell| shell.path == rest)
                    .map(|shell| ContextAction::StartTerminal {
                        project_id: Some(project_id.clone()),
                        pane_anchor: None,
                        shell: Some(shell.path.clone()),
                        command: None,
                        title_base: Some(shell.label.clone()),
                    })
            } else if let Some(rest) = id.strip_prefix("project.new.agent:") {
                agents
                    .iter()
                    .find(|agent| agent.command == rest)
                    .map(|agent| ContextAction::StartTerminal {
                        project_id: Some(project_id.clone()),
                        pane_anchor: None,
                        shell: None,
                        command: Some(agent.command.clone()),
                        title_base: Some(agent.label.clone()),
                    })
            } else if let Some(opener_id) = id.strip_prefix("project.open:") {
                Some(ContextAction::OpenProjectWith {
                    project_id: project_id.clone(),
                    path: path.clone(),
                    opener_id: opener_id.to_string(),
                })
            } else {
                match id {
                    "project.hand-to-bot" => Some(ContextAction::HandToBot(project_id.clone())),
                    "project.run-workflow" => Some(ContextAction::RunWorkflow(project_id.clone())),
                    "project.rename" => Some(ContextAction::RenameProject(project_id.clone())),
                    "project.edit-path" => Some(ContextAction::EditProjectPath(project_id.clone())),
                    "project.remove" => Some(ContextAction::RemoveProject(project_id.clone())),
                    _ => None,
                }
            }
        }
        ContextTarget::Workspace { workspace_id, .. } => match id {
            "ws.add-project" => Some(ContextAction::AddProjectToWorkspace(workspace_id.clone())),
            "ws.rename" => Some(ContextAction::RenameWorkspace(workspace_id.clone())),
            "ws.toggle" => Some(ContextAction::ToggleWorkspace(workspace_id.clone())),
            "ws.remove" => Some(ContextAction::RemoveWorkspace(workspace_id.clone())),
            _ => None,
        },
        ContextTarget::NewTerminal {
            project_id,
            pane_anchor,
            shells,
            agents,
        } => {
            if let Some(rest) = id.strip_prefix("start.shell:") {
                shells
                    .iter()
                    .find(|shell| shell.path == rest)
                    .map(|shell| ContextAction::StartTerminal {
                        project_id: project_id.clone(),
                        pane_anchor: pane_anchor.clone(),
                        shell: Some(shell.path.clone()),
                        command: None,
                        title_base: Some(shell.label.clone()),
                    })
            } else if let Some(rest) = id.strip_prefix("start.agent:") {
                agents
                    .iter()
                    .find(|agent| agent.command == rest)
                    .map(|agent| ContextAction::StartTerminal {
                        project_id: project_id.clone(),
                        pane_anchor: pane_anchor.clone(),
                        shell: None,
                        command: Some(agent.command.clone()),
                        title_base: Some(agent.label.clone()),
                    })
            } else {
                None
            }
        }
        ContextTarget::ChatFileLink { path, line, column, .. } => {
            if let Some(rest) = id.strip_prefix("link:editor:") {
                Some(ContextAction::ChatFileOpen {
                    path: path.clone(),
                    line: *line,
                    column: *column,
                    opener_id: Some(rest.to_string()),
                    force_default: false,
                })
            } else {
                match id {
                    "link:folder" | "link:default" => Some(ContextAction::ChatFileOpen {
                        path: path.clone(),
                        line: *line,
                        column: *column,
                        opener_id: None,
                        force_default: true,
                    }),
                    "link:reviewer" => Some(ContextAction::ChatFileOpen {
                        path: path.clone(),
                        line: *line,
                        column: *column,
                        opener_id: None,
                        force_default: false,
                    }),
                    "link:reveal" => Some(ContextAction::ChatFileReveal(path.clone())),
                    "link:copy" => Some(ContextAction::ChatFileCopyPath(path.clone())),
                    _ => None,
                }
            }
        }
    }
}

/// Menu rows that use the danger colour.
pub fn is_danger_id(id: &str) -> bool {
    matches!(
        id,
        "project.remove" | "ws.remove" | "tab.close" | "tab.close-others" | "close:terminal"
    )
}

/// Context rows carrying a shortcut hint (from the shell model).
pub fn row_shortcut(item: &MenuItem) -> Option<String> {
    match item.action {
        Some(ShellAction::SplitRight) => Some("Ctrl+Shift+D".to_string()),
        Some(ShellAction::SplitDown) => Some("Alt+Shift+D".to_string()),
        Some(ShellAction::CloseTab) => Some("Ctrl+Shift+W".to_string()),
        _ => item.shortcut.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(path: &str, label: &str) -> ShellEntry {
        ShellEntry {
            path: path.into(),
            label: label.into(),
        }
    }

    fn agent(command: &str, label: &str) -> AgentEntry {
        AgentEntry {
            command: command.into(),
            label: label.into(),
        }
    }

    fn opener(id: &str, label: &str) -> OpenerEntry {
        OpenerEntry {
            id: id.into(),
            label: label.into(),
        }
    }

    fn ids(items: &[MenuItem]) -> Vec<&str> {
        items.iter().map(|item| item.id.as_str()).collect()
    }

    #[test]
    fn terminal_menu_has_split_chat_close_and_clipboard_rows() {
        let items = terminal_items("s1", true, true, false, true, true);
        let got = ids(&items);
        assert!(got.contains(&"tab.split"));
        let split_rows = ids(&items.iter().find(|i| i.id == "tab.split").unwrap().submenu);
        assert!(split_rows.contains(&"tab.split-right"));
        assert!(split_rows.contains(&"tab.split-down"));
        assert!(got.contains(&"tab.chat"));
        assert!(got.contains(&"tab.handoff"));
        assert!(got.contains(&"tab.close"));
        assert!(got.contains(&"tab.close-others"));
        assert!(got.contains(&"ctx.copy"));
        assert!(got.contains(&"ctx.paste"));
        assert!(got.contains(&"ctx.select-all"));
        let split = items.iter().find(|i| i.id == "tab.split").unwrap();
        assert_eq!(split.submenu.len(), 2);
    }

    #[test]
    fn terminal_menu_hides_rows_by_availability() {
        let items = terminal_items("s1", false, true, false, false, false);
        let got = ids(&items);
        assert!(!got.contains(&"tab.split"));
        assert!(!got.contains(&"tab.handoff"));
        assert!(!got.contains(&"tab.close-others"));
        assert!(got.contains(&"tab.close"));
        assert!(got.contains(&"tab.chat"));
    }

    #[test]
    fn shell_tabs_have_no_chat_row() {
        let items = terminal_items("s1", true, false, false, true, false);
        let got = ids(&items);
        assert!(!got.contains(&"tab.chat"));
    }

    #[test]
    fn terminal_menu_maps_actions_to_the_clicked_session() {
        let target = ContextTarget::TerminalTab {
            session_id: "s9".into(),
            in_layout: true,
            has_chat: true,
            chat_is_open: false,
            has_view: true,
            has_others: true,
        };
        assert_eq!(
            action_for(&target, "tab.close"),
            Some(ContextAction::CloseSession("s9".into()))
        );
        assert_eq!(
            action_for(&target, "tab.close-others"),
            Some(ContextAction::CloseOtherSessions("s9".into()))
        );
        assert_eq!(
            action_for(&target, "tab.handoff"),
            Some(ContextAction::ContinueInNewSession("s9".into()))
        );
        assert_eq!(action_for(&target, "tab.split-right"), Some(ContextAction::SplitRight));
        assert_eq!(action_for(&target, "tab.chat"), Some(ContextAction::ToggleChat));
        assert_eq!(action_for(&target, "ctx.copy"), Some(ContextAction::CopySelection));
        assert_eq!(action_for(&target, "ctx.paste"), Some(ContextAction::PasteSelection));
        assert_eq!(action_for(&target, "ctx.select-all"), Some(ContextAction::SelectAll));
    }

    #[test]
    fn new_terminal_menu_lists_shells_then_agents_with_hint() {
        let shells = vec![shell("C:\\pwsh.exe", "PowerShell 7"), shell("C:\\cmd.exe", "Command Prompt")];
        let agents = vec![agent("pi", "Pi"), agent("claude", "Claude")];
        let items = new_terminal_items(&shells, &agents);
        let got = ids(&items);
        assert_eq!(
            got,
            [
                "start.shell:C:\\pwsh.exe",
                "start.shell:C:\\cmd.exe",
                "start.agent:pi",
                "start.agent:claude"
            ]
        );
        assert_eq!(items[0].value.as_deref(), Some("Ctrl+T"));
        assert!(items[2].group_start, "agents start a new group");
    }

    #[test]
    fn new_terminal_menu_resolves_shell_and_agent_actions() {
        let shells = vec![shell("C:\\pwsh.exe", "PowerShell 7")];
        let agents = vec![agent("claude", "Claude")];
        let target = ContextTarget::NewTerminal {
            project_id: Some("p1".into()),
            pane_anchor: Some("s1".into()),
            shells,
            agents,
        };
        assert_eq!(
            action_for(&target, "start.shell:C:\\pwsh.exe"),
            Some(ContextAction::StartTerminal {
                project_id: Some("p1".into()),
                pane_anchor: Some("s1".into()),
                shell: Some("C:\\pwsh.exe".into()),
                command: None,
                title_base: Some("PowerShell 7".into()),
            })
        );
        assert_eq!(
            action_for(&target, "start.agent:claude"),
            Some(ContextAction::StartTerminal {
                project_id: Some("p1".into()),
                pane_anchor: Some("s1".into()),
                shell: None,
                command: Some("claude".into()),
                title_base: Some("Claude".into()),
            })
        );
        assert_eq!(action_for(&target, "start.shell:missing"), None);
    }

    #[test]
    fn project_menu_matches_old_sections_and_actions() {
        let shells = vec![shell("C:\\pwsh.exe", "PowerShell 7")];
        let agents = vec![agent("pi", "Pi")];
        let openers = vec![opener("vscode", "VS Code")];
        let items = project_items("p1", &shells, &agents, &openers, true);
        let got = ids(&items);
        assert_eq!(
            got,
            [
                "project.new",
                "project.open",
                "project.hand-to-bot",
                "project.run-workflow",
                "project.rename",
                "project.edit-path",
                "project.remove"
            ]
        );
        let new = &items[0].submenu;
        assert_eq!(new.len(), 2);
        assert_eq!(new[0].id, "project.new.shell:C:\\pwsh.exe");
        assert_eq!(new[1].id, "project.new.agent:pi");
        assert_eq!(items[1].submenu[0].id, "project.open:vscode");
        assert!(items.iter().find(|i| i.id == "project.remove").unwrap().group_start);

        let target = ContextTarget::Project {
            project_id: "p1".into(),
            path: "C:\\proj".into(),
            collapsed: false,
            shells,
            agents,
            openers: vec![opener("vscode", "VS Code")],
            workflows: true,
        };
        assert_eq!(
            action_for(&target, "project.rename"),
            Some(ContextAction::RenameProject("p1".into()))
        );
        assert_eq!(
            action_for(&target, "project.remove"),
            Some(ContextAction::RemoveProject("p1".into()))
        );
        assert_eq!(
            action_for(&target, "project.hand-to-bot"),
            Some(ContextAction::HandToBot("p1".into()))
        );
        assert_eq!(
            action_for(&target, "project.open:vscode"),
            Some(ContextAction::OpenProjectWith {
                project_id: "p1".into(),
                path: "C:\\proj".into(),
                opener_id: "vscode".into(),
            })
        );
    }

    #[test]
    fn project_menu_omits_empty_submenus() {
        let items = project_items("p1", &[], &[], &[], false);
        let got = ids(&items);
        assert!(!got.contains(&"project.run-workflow"));
        assert!(!got.contains(&"project.new"));
        assert!(!got.contains(&"project.open"));
        assert!(got.contains(&"project.rename"));
    }

    #[test]
    fn workspace_menu_reflects_collapse_state_and_actions() {
        let collapsed = workspace_items(true);
        let expanded = workspace_items(false);
        assert_eq!(collapsed[2].label, "Expand");
        assert_eq!(expanded[2].label, "Collapse");
        let target = ContextTarget::Workspace {
            workspace_id: "w1".into(),
            collapsed: false,
        };
        assert_eq!(
            action_for(&target, "ws.add-project"),
            Some(ContextAction::AddProjectToWorkspace("w1".into()))
        );
        assert_eq!(
            action_for(&target, "ws.rename"),
            Some(ContextAction::RenameWorkspace("w1".into()))
        );
        assert_eq!(
            action_for(&target, "ws.toggle"),
            Some(ContextAction::ToggleWorkspace("w1".into()))
        );
        assert_eq!(
            action_for(&target, "ws.remove"),
            Some(ContextAction::RemoveWorkspace("w1".into()))
        );
    }

    #[test]
    fn danger_ids_are_marked() {
        assert!(is_danger_id("project.remove"));
        assert!(is_danger_id("ws.remove"));
        assert!(is_danger_id("tab.close"));
        assert!(!is_danger_id("project.rename"));
        assert!(!is_danger_id("tab.chat"));
    }

    #[test]
    fn row_shortcut_matches_old_terminal_menu_hints() {
        let items = terminal_items("s1", true, true, false, true, true);
        let split = items.iter().find(|i| i.id == "tab.split").unwrap();
        let right = &split.submenu[0];
        assert_eq!(row_shortcut(right).as_deref(), Some("Ctrl+Shift+D"));
        let down = &split.submenu[1];
        assert_eq!(row_shortcut(down).as_deref(), Some("Alt+Shift+D"));
        let close = items.iter().find(|i| i.id == "tab.close").unwrap();
        assert_eq!(row_shortcut(close).as_deref(), Some("Ctrl+Shift+W"));
    }

    #[test]
    fn items_for_dispatches_each_target() {
        let target = ContextTarget::Workspace {
            workspace_id: "w1".into(),
            collapsed: true,
        };
        let items = items_for(&target);
        assert!(items.iter().any(|i| i.id == "ws.add-project"));
        let target = ContextTarget::NewTerminal {
            project_id: None,
            pane_anchor: None,
            shells: vec![shell("C:\\cmd.exe", "Command Prompt")],
            agents: vec![],
        };
        assert_eq!(items_for(&target)[0].label, "Command Prompt");
    }
    #[test]
    fn chat_file_link_menu_matches_old_link_panel_actions() {
        let path = "C:/a/b.rs".to_string();
        let missing = ContextTarget::ChatFileLink {
            path: path.clone(),
            line: Some(7),
            column: None,
            is_directory: false,
            missing: true,
            editors: Vec::new(),
            reviewer_enabled: false,
        };
        let items = items_for(&missing);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "link:copy");
        assert_eq!(
            action_for(&missing, "link:copy"),
            Some(ContextAction::ChatFileCopyPath(path.clone()))
        );
        let editors = vec![
            LinkOpenEditor {
                id: "code".into(),
                label: "VS Code".into(),
            },
            LinkOpenEditor {
                id: "zed".into(),
                label: "Zed".into(),
            },
        ];
        let file = ContextTarget::ChatFileLink {
            path: path.clone(),
            line: Some(7),
            column: Some(2),
            is_directory: false,
            missing: false,
            editors,
            reviewer_enabled: false,
        };
        let items = items_for(&file);
        let open = items.iter().find(|item| item.id == "link:editor").expect("editor submenu");
        assert_eq!(open.submenu[0].id, "link:editor:code");
        assert_eq!(open.submenu[0].label, "Open in VS Code");
        assert_eq!(
            action_for(&file, "link:editor:code"),
            Some(ContextAction::ChatFileOpen {
                path: path.clone(),
                line: Some(7),
                column: Some(2),
                opener_id: Some("code".into()),
                force_default: false,
            })
        );
        assert_eq!(
            action_for(&file, "link:default"),
            Some(ContextAction::ChatFileOpen {
                path: path.clone(),
                line: Some(7),
                column: Some(2),
                opener_id: None,
                force_default: true,
            })
        );
        assert_eq!(
            action_for(&file, "link:reveal"),
            Some(ContextAction::ChatFileReveal(path.clone()))
        );
        let directory = ContextTarget::ChatFileLink {
            path: path.clone(),
            line: None,
            column: None,
            is_directory: true,
            missing: false,
            editors: Vec::new(),
            reviewer_enabled: false,
        };
        assert_eq!(
            action_for(&directory, "link:folder"),
            Some(ContextAction::ChatFileOpen {
                path: path.clone(),
                line: None,
                column: None,
                opener_id: None,
                force_default: true,
            })
        );
        assert!(!items_for(&directory).iter().any(|item| item.id == "link:editor"));

        let deck = ContextTarget::ChatFileLink {
            path: "C:/a/deck.pptx".into(),
            line: None,
            column: None,
            is_directory: false,
            missing: false,
            editors: Vec::new(),
            reviewer_enabled: true,
        };
        let deck_items = items_for(&deck);
        assert_eq!(deck_items[0].id, "link:reviewer");
        assert_eq!(deck_items[0].label, "Open in Presentation Reviewer");
        assert_eq!(
            action_for(&deck, "link:reviewer"),
            Some(ContextAction::ChatFileOpen {
                path: "C:/a/deck.pptx".into(),
                line: None,
                column: None,
                opener_id: None,
                force_default: false,
            })
        );
        let disabled = ContextTarget::ChatFileLink {
            path: "C:/a/deck.pptx".into(), line: None, column: None, is_directory: false,
            missing: false, editors: Vec::new(), reviewer_enabled: false,
        };
        assert!(!items_for(&disabled).iter().any(|item| item.id == "link:reviewer"));
        let legacy = ContextTarget::ChatFileLink {
            path: "C:/a/legacy.ppt".into(), line: None, column: None, is_directory: false,
            missing: false, editors: Vec::new(), reviewer_enabled: true,
        };
        assert!(!items_for(&legacy).iter().any(|item| item.id == "link:reviewer"));
    }
}
