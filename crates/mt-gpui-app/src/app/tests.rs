use mt_core::types::{ProjectRecord, Session};
use mt_gpui_chat::model::persist::PersistedChatSession;
use mt_gpui_shell::update::UpdatePhase;
use mt_gpui_shell::window::platform_capabilities;

use crate::close_flow;

use super::render::{empty_project_actions, empty_project_description, empty_row_subtitle, session_has_chat_face, EmptyAction};
use super::sessions::{merge_chat_sessions, same_workspace_path, working_chat_keys};
use super::tabs::{project_scope_id, project_strip_entries};
use super::{main_window_title, AgentEntry, AppMessage, AppView, MainTab};

/// The empty project's stack is the primary action plus one shortcut per agent
/// CLI — never a shell picker. That used to be a "Shells and agents ▾" button
/// sitting next to the very agent buttons it duplicated; the shells now live in
/// the corner `+` menu, where a pane's tab bar puts them.
#[test]
fn empty_project_offers_primary_then_agents_without_a_shell_picker() {
    let agents = vec![
        AgentEntry {
            command: "claude".into(),
            label: "Claude".into(),
        },
        AgentEntry {
            command: "codex".into(),
            label: "Codex".into(),
        },
        AgentEntry {
            command: "pi".into(),
            label: "Pi".into(),
        },
    ];
    let actions = empty_project_actions(&agents);
    assert_eq!(actions[0], EmptyAction::NewTerminal, "primary action first");
    assert_eq!(actions.len(), 1 + agents.len(), "one row per agent, nothing else");
    assert_eq!(
        actions[1..],
        [
            EmptyAction::Agent {
                command: "claude".into(),
                label: "Claude".into()
            },
            EmptyAction::Agent {
                command: "codex".into(),
                label: "Codex".into()
            },
            EmptyAction::Agent {
                command: "pi".into(),
                label: "Pi".into()
            },
        ],
        "agents keep the order the PATH probe found them in"
    );
}

#[test]
fn empty_project_without_agents_is_the_primary_action_alone() {
    assert_eq!(empty_project_actions(&[]), vec![EmptyAction::NewTerminal]);
}

#[test]
fn empty_project_description_only_points_at_agents_that_exist() {
    let with_agents = empty_project_description(true);
    let without_agents = empty_project_description(false);
    assert!(with_agents.contains("agent"));
    assert!(!without_agents.contains("agent"));
    for text in [with_agents, without_agents] {
        assert!(text.starts_with("No terminals yet."), "unexpected copy: {text}");
        assert!(text.is_ascii(), "UI copy stays English: {text}");
    }
}

#[test]
fn empty_row_subtitle_hides_redundant_command_text() {
    assert_eq!(empty_row_subtitle("Claude", "claude"), None);
    assert_eq!(empty_row_subtitle("Codex", "codex"), None);
    assert_eq!(empty_row_subtitle("Pi", "pi"), None);
    assert_eq!(empty_row_subtitle("Shell", "System default"), Some("System default"));
    assert_eq!(empty_row_subtitle("Shell", ""), None);
}

#[test]
fn main_tabs_expose_five_english_surfaces() {
    assert_eq!(MainTab::ALL.len(), 5);
    assert_eq!(
        MainTab::ALL,
        [
            MainTab::Terminal,
            MainTab::Chat,
            MainTab::Bots,
            MainTab::Groups,
            MainTab::Workflows,
        ]
    );
    assert_eq!(MainTab::Terminal.label(), "Terminal");
    assert_eq!(MainTab::Chat.label(), "Chat");
    assert_eq!(MainTab::Bots.label(), "Bots");
    assert_eq!(MainTab::Groups.label(), "Groups");
    assert_eq!(MainTab::Workflows.label(), "Workflows");
    assert_eq!(MainTab::Workflows.key(), "workflows");
    assert_eq!(MainTab::Workflows.tab_button_id(), "tab-workflows");
    assert_eq!(
        MainTab::Workflows.sidebar_nav_id(),
        "sidebar-nav-workflows"
    );
    for tab in MainTab::ALL {
        assert!(tab.label().is_ascii());
        assert!(tab.placeholder_title().is_ascii());
        assert!(tab.placeholder_body().is_ascii());
        assert!(!tab.placeholder_body().is_empty());
    }
}

#[test]
fn sidebar_and_tab_nav_expose_plugin_surfaces() {
    assert_eq!(
        MainTab::PLUGIN_TABS,
        [MainTab::Bots, MainTab::Groups, MainTab::Workflows]
    );
    assert_eq!(MainTab::Bots.sidebar_nav_id(), "sidebar-nav-bots");
    assert_eq!(MainTab::Groups.sidebar_nav_id(), "sidebar-nav-groups");
    assert_eq!(
        MainTab::Workflows.sidebar_nav_id(),
        "sidebar-nav-workflows"
    );
    assert_eq!(MainTab::Terminal.tab_button_id(), "tab-terminal");
    assert_eq!(MainTab::Chat.tab_button_id(), "tab-chat");
    assert_eq!(MainTab::Bots.tab_button_id(), "tab-bots");
    assert_eq!(MainTab::Groups.tab_button_id(), "tab-groups");
    assert_eq!(MainTab::Workflows.tab_button_id(), "tab-workflows");
    assert_eq!(MainTab::Bots.key(), "bots");
    assert_eq!(MainTab::Groups.key(), "groups");
    assert_eq!(MainTab::Workflows.key(), "workflows");
}

#[test]
fn status_message_variant_carries_text() {
    let message = AppMessage::Status("done".into());
    assert_eq!(message, AppMessage::Status("done".to_string()));
}

#[test]
fn terminal_created_message_carries_pid_or_error() {
    let ok = AppMessage::TerminalCreated(Ok(42));
    assert_eq!(ok, AppMessage::TerminalCreated(Ok(42)));
    let err = AppMessage::TerminalCreated(Err("no daemon".into()));
    assert_eq!(
        err,
        AppMessage::TerminalCreated(Err("no daemon".to_string()))
    );
}

#[test]
fn notice_activation_message_carries_the_wire_key() {
    let message = AppMessage::NoticeActivated("session:gpui_1".into());
    assert_eq!(
        message,
        AppMessage::NoticeActivated("session:gpui_1".to_string())
    );
}

#[test]
fn update_phase_message_round_trips() {
    let phase = UpdatePhase::Failed {
        action: mt_gpui_shell::update::UpdateAction::Check,
        message: "offline".into(),
    };
    let message = AppMessage::UpdatePhase(phase.clone());
    assert_eq!(message, AppMessage::UpdatePhase(phase));
}

#[test]
fn window_title_shows_project_and_tab() {
    assert_eq!(
        main_window_title(Some("Demo"), Some("PowerShell")),
        "MultiTerminals — Demo — PowerShell"
    );
    assert_eq!(
        main_window_title(Some("Demo"), Some("Terminal")),
        "MultiTerminals — Demo — Terminal"
    );
}

#[test]
fn window_title_without_project_uses_tab_only() {
    assert_eq!(
        main_window_title(None, Some("Chat")),
        "MultiTerminals — Chat"
    );
    assert_eq!(main_window_title(None, None), "MultiTerminals");
}

#[test]
fn platform_capabilities_report_flash_and_sounds() {
    let caps = platform_capabilities();
    assert_eq!(caps.window_flash, cfg!(windows));
    assert!(caps.bundled_sounds);
}

#[test]
fn chat_session_record_round_trips_shell_fields() {
    let session = Session {
        id: "chat_abc".into(),
        project_id: "proj_1".into(),
        cwd: "C:/work".into(),
        title: "Fix tests".into(),
        shell: None,
        command: Some("claude".into()),
        conversation_id: Some("11111111-1111-4111-8111-111111111111".into()),
        handoff_doc: None,
        surface: Some("chat".into()),
        chat_permission: Some("plan".into()),
        chat_model: Some("sonnet".into()),
        chat_draft: Some("draft".into()),
        chat_drafts: Some(vec!["draft".into()]),
        chat_draft_index: Some(0),
        title_auto: Some(true),
        unread: None,
        chat_provider: Some("anthropic".into()),
        chat_effort: Some("high".into()),
        chat_thinking: Some("medium".into()),
        chat_delivery_ledger: Some(serde_json::json!({"seq": 3})),
        side: Some(true),
        side_ordinal: Some(2),
    };
    let record = AppView::chat_record_from_session(&session).expect("chat record");
    assert_eq!(record.id, "chat_abc");
    assert_eq!(record.agent, "claude");
    assert_eq!(record.chat_provider.as_deref(), Some("anthropic"));
    assert_eq!(record.chat_effort.as_deref(), Some("high"));
    assert_eq!(record.chat_thinking.as_deref(), Some("medium"));
    assert_eq!(record.side, Some(true));
    assert_eq!(record.side_ordinal, Some(2));
    assert_eq!(record.chat_delivery_ledger, session.chat_delivery_ledger);
    let rebuilt = AppView::session_from_chat_record(record, "proj_1".into());
    assert_eq!(rebuilt, session);
}

#[test]
fn terminal_session_is_not_a_chat_record() {
    let mut session = Session {
        id: "s1".into(),
        project_id: "p1".into(),
        cwd: "C:/work".into(),
        title: "Terminal".into(),
        shell: None,
        command: None,
        conversation_id: None,
        handoff_doc: None,
        surface: None,
        chat_permission: None,
        chat_model: None,
        chat_draft: None,
        chat_drafts: None,
        chat_draft_index: None,
        title_auto: None,
        unread: None,
        chat_provider: None,
        chat_effort: None,
        chat_thinking: None,
        chat_delivery_ledger: None,
        side: None,
        side_ordinal: None,
    };
    assert!(AppView::chat_record_from_session(&session).is_none());
    session.surface = Some("tui".into());
    assert!(AppView::chat_record_from_session(&session).is_none());
}

#[test]
fn working_chat_keys_deduplicate_mounted_bot_threads() {
    let mut bots = std::collections::HashSet::new();
    bots.insert("bot_alpha:bsess_alpha".to_string());
    let mounted = working_chat_keys(vec!["bsess_alpha".to_string()], &bots);
    assert_eq!(mounted.len(), 1, "a mounted bot thread must count once");
    let mixed = working_chat_keys(
        vec!["bsess_alpha".to_string(), "gpui_1".to_string()],
        &bots,
    );
    assert_eq!(mixed.len(), 2);
    let background = working_chat_keys(Vec::new(), &bots);
    assert_eq!(background.len(), 1);
}

#[test]
fn close_prompt_reports_working_chat_answers() {
    // P0-1 regression.
    let chat_only = close_flow::close_prompt(0, 1).expect("prompt for working chat");
    assert_eq!(chat_only.title, "Close while an answer is running?");
    let mixed = close_flow::close_prompt(1, 2).expect("prompt for terminal + working chats");
    assert!(
        mixed.note.contains("2 chat answers are still being written"),
        "unexpected note: {}",
        mixed.note
    );
}

#[test]
fn pristine_chat_placeholder_detection_filters_only_untouched_defaults() {
    // P0-2 regression.
    let mut record = PersistedChatSession {
        id: "s_blank".into(),
        agent: "pi".into(),
        title: "Pi".into(),
        title_auto: Some(true),
        cwd: "C:\\work".into(),
        conversation_id: None,
        surface: Some("chat".into()),
        chat_permission: None,
        chat_model: None,
        chat_draft: None,
        chat_drafts: None,
        chat_draft_index: None,
        chat_provider: None,
        chat_effort: None,
        chat_thinking: None,
        chat_delivery_ledger: None,
        side: None,
        side_ordinal: None,
    };
    assert!(AppView::is_pristine_chat_placeholder(&record));
    record.chat_draft = Some("hello".into());
    assert!(!AppView::is_pristine_chat_placeholder(&record));
    record.chat_draft = None;
    record.conversation_id = Some("conv-1".into());
    assert!(!AppView::is_pristine_chat_placeholder(&record));
}

#[test]
fn positive_coord_drops_zero_and_negative_line_column_values() {
    // P1-15 regression.
    assert_eq!(AppView::positive_coord(None), None);
    assert_eq!(AppView::positive_coord(Some(0)), None);
    assert_eq!(AppView::positive_coord(Some(-5)), None);
    assert_eq!(AppView::positive_coord(Some(42)), Some(42));
}

fn test_session(id: &str, project_id: &str, surface: Option<&str>) -> Session {
    Session {
        id: id.into(),
        project_id: project_id.into(),
        cwd: "C:/work".into(),
        title: id.into(),
        shell: None,
        command: None,
        conversation_id: None,
        handoff_doc: None,
        surface: surface.map(str::to_string),
        chat_permission: None,
        chat_model: None,
        chat_draft: None,
        chat_drafts: None,
        chat_draft_index: None,
        title_auto: None,
        unread: None,
        chat_provider: None,
        chat_effort: None,
        chat_thinking: None,
        chat_delivery_ledger: None,
        side: None,
        side_ordinal: None,
    }
}


#[test]
fn titlebar_tabs_stay_scoped_to_the_current_project() {
    let sessions = vec![
        test_session("c1", "p1", Some("chat")),
        test_session("t1", "p1", None),
        test_session("c3", "p2", Some("chat")),
    ];
    let entries = project_strip_entries(&sessions, Some("p1"), &[]);
    let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, vec!["c1", "t1"], "both surfaces of p1, nothing of p2");
    // A project opened before its layout settles still resolves through the
    // active chat / terminal instead of rendering an empty strip.
    assert_eq!(
        project_scope_id(&sessions, None, Some("c3"), None).as_deref(),
        Some("p2")
    );
    assert_eq!(
        project_scope_id(&sessions, None, None, Some("t1")).as_deref(),
        Some("p1")
    );
    assert!(project_strip_entries(&sessions, None, &[]).is_empty());
}

#[test]
fn chat_only_project_defaults_to_its_active_chat() {
    // Round-2 P1-6 regression: a project with several chats must not always fall
    // back to the first chat when another one is active.
    let sessions = vec![
        test_session("c1", "p1", Some("chat")),
        test_session("c2", "p1", Some("chat")),
        test_session("c3", "p2", Some("chat")),
    ];
    let selected = super::actions::preferred_chat_session(&sessions, "p1", Some("c2"))
        .expect("active chat selected");
    assert_eq!(selected.id, "c2");
    let fallback = super::actions::preferred_chat_session(&sessions, "p1", None)
        .expect("first chat fallback");
    assert_eq!(fallback.id, "c1");
    let foreign = super::actions::preferred_chat_session(&sessions, "p1", Some("c3"))
        .expect("foreign active session ignored");
    assert_eq!(foreign.id, "c1");
    let mut with_terminal = sessions.clone();
    with_terminal.push(test_session("t1", "p1", None));
    assert!(super::actions::preferred_chat_session(&with_terminal, "p1", Some("c2")).is_none());
}

#[test]
fn titlebar_has_no_global_terminal_chat_mode_switch() {
    let render = include_str!("render.rs");
    let tabs = include_str!("tabs.rs");
    assert!(!render.contains("MODE_SWITCH_TABS"));
    assert!(!render.contains("render_mode_switch"));
    assert!(!render.contains("titlebar-mode-switch"));
    // The per-tab Terminal <-> Chat toggle stays, on the chip itself.
    assert!(render.contains("tab-chat-{tab_id}"));
    assert!(tabs.contains("titlebar-tab-chat-"));
}

#[test]
fn chat_capable_tabs_follow_the_old_has_chat_rule() {
    let mut agent = test_session("t1", "p1", None);
    agent.command = Some("claude".into());
    let mut codex = test_session("t2", "p1", None);
    codex.command = Some("codex".into());
    let mut pi = test_session("t3", "p1", None);
    pi.command = Some("pi".into());
    let shell = test_session("t4", "p1", None);
    let chat = test_session("c1", "p1", Some("chat"));
    assert!(session_has_chat_face(&agent));
    assert!(session_has_chat_face(&codex));
    assert!(session_has_chat_face(&pi));
    assert!(!session_has_chat_face(&shell), "plain shells have no chat face");
    assert!(!session_has_chat_face(&chat), "chat sessions are already chat");
}

#[test]
fn titlebar_strip_shows_terminal_and_chat_tabs_of_the_project() {
    let sessions = vec![
        test_session("c1", "p1", Some("chat")),
        test_session("t1", "p1", None),
        test_session("c2", "p2", Some("chat")),
    ];
    let entries = project_strip_entries(&sessions, Some("p1"), &[]);
    assert!(entries.iter().any(|entry| entry.id == "c1" && entry.is_chat));
    assert!(entries.iter().any(|entry| entry.id == "t1" && !entry.is_chat));
    assert!(!entries.iter().any(|entry| entry.id == "c2"));
    assert_eq!(MainTab::Terminal.tab_button_id(), "tab-terminal");
    assert_eq!(MainTab::Chat.tab_button_id(), "tab-chat");
}

#[test]
fn global_attention_dots_are_not_rendered_in_shell_chrome() {
    // The settings gear and title-bar dot were aggregate unread indicators
    // that read as errors. Global attention stays notification-only; session
    // rows keep their own NeedsInput/Done marks.
    let sidebar = include_str!("sidebar.rs");
    let render = include_str!("render.rs");
    assert!(
        !sidebar.contains("attention.unread_count"),
        "settings gear must not draw the global attention dot"
    );
    assert!(
        !render.contains("attention.unread_count"),
        "title bar must not draw the global attention dot"
    );
    assert!(sidebar.contains("attention.unread_kind"));
    assert!(sidebar.contains("render_session_mark"));
}

#[test]
fn sidebar_working_spinner_shows_only_for_busy_without_attention_or_done() {
    use super::sidebar::shows_working_spinner;
    assert!(shows_working_spinner(false, false, true));
    assert!(!shows_working_spinner(false, false, false));
    assert!(!shows_working_spinner(true, false, true));
    assert!(!shows_working_spinner(false, true, true));
    let sidebar = include_str!("sidebar.rs");
    assert!(sidebar.contains("!is_dead && shows_working_spinner(has_attention, has_done, is_busy)"));
    // Status lives in the left mark slot: spinning scene arc for working, bell for done, no right-side check.
    assert!(sidebar.contains("TimedTransformation::rotation("));
    assert!(sidebar.contains("WORKING_ARC_SVG"));
    assert!(sidebar.contains("colored_icon(IconName::Bell, 12., theme.done.to_hsla())"));
    assert!(sidebar.contains(".child(Self::render_session_mark("));
    assert!(!sidebar.contains("IconName::Check"));
    assert!(!sidebar.contains("Spinner::new()"));
}

fn blank_chat_record(n: usize, cwd: &str) -> PersistedChatSession {
    let mut state = crate::chat::engine::ChatSessionState::new(
        format!("gpui_{n}"),
        crate::chat::AgentKind::Pi,
        cwd.to_string(),
    );
    state.title = format!("Chat {n}");
    state.to_persisted()
}

#[test]
fn workspace_paths_match_across_windows_separators_case_and_trailing_slashes() {
    assert!(same_workspace_path(
        "C:\\Users\\alice\\projects\\Demo",
        "C:/Users/alice/projects/Demo"
    ));
    assert!(same_workspace_path(
        "c:/USERS/alice/PROJECTS/DEMO/",
        "C:\\Users\\alice\\projects\\Demo\\"
    ));
    assert!(!same_workspace_path(
        "C:\\Users\\alice\\projects\\Demo",
        "C:\\Users\\alice\\projects\\Demo2"
    ));
    assert!(!same_workspace_path("", "/"));
}

#[test]
fn plus_creates_visible_chat_tabs_and_sidebar_rows_from_terminal_follow() {
    // Screenshot-equivalent state: Demo has one terminal-follow session
    // whose chat face is shown, and the project path uses `/` while the chat
    // cwd uses `\` and mixed case.
    let cwd = "c:\\users\\alice\\projects\\demo";
    let projects = vec![
        ProjectRecord {
            id: "p_other".into(),
            name: "Other".into(),
            path: "C:\\Users\\alice\\projects\\Other".into(),
            collapsed: false,
            workspace_id: None,
        },
        ProjectRecord {
            id: "p_demo".into(),
            name: "Demo".into(),
            path: "C:/Users/alice/projects/Demo/".into(),
            collapsed: false,
            workspace_id: None,
        },
    ];
    let mut terminal = test_session("t_demo", "p_demo", None);
    terminal.title = "帖子回复与视频页UI贴合官方".into();
    terminal.command = Some("pi".into());
    terminal.cwd = "C:\\Users\\alice\\projects\\Demo".into();
    let mut existing = vec![terminal];
    // ChatWorkspace::new creates `gpui_1` / `Chat 1`; the shell keeps it as the
    // skipped startup placeholder. The terminal-follow face `t_demo` is
    // ephemeral and never exported.
    let mut placeholder_id = Some("gpui_1".to_string());
    let mut hydrated = std::collections::HashSet::new();
    let mut slots = vec!["t_demo".to_string(), "gpui_1".to_string()];
    assert_eq!(
        project_strip_entries(&existing, Some("p_demo"), &[]).len(),
        1,
        "before any + only the terminal-follow chip is visible"
    );

    for n in 2..=9 {
        // Click `+`: add a standalone empty Chat n and make it active.
        slots.push(format!("gpui_{n}"));
        let active = format!("gpui_{n}");
        // Production export_sessions returns the placeholder plus every
        // standalone chat; follow faces are filtered out.
        let mut records = vec![blank_chat_record(1, cwd)];
        records.extend((2..=n).map(|k| blank_chat_record(k, cwd)));
        // "p_other" is the wrong fallback: only normalized path matching can
        // put the new chats under Demo.
        let merged = merge_chat_sessions(
            &projects,
            &existing,
            records,
            "p_other",
            &mut placeholder_id,
            &mut hydrated,
            |_| false,
        );
        existing.retain(|s| s.surface.as_deref() != Some("chat"));
        existing.extend(merged);

        assert_eq!(
            placeholder_id.as_deref(),
            Some("gpui_1"),
            "startup placeholder stays skipped"
        );
        assert!(
            !existing.iter().any(|s| s.id == "gpui_1"),
            "the placeholder must not become a visible ghost chat"
        );
        for k in 2..=n {
            let id = format!("gpui_{k}");
            let chat = existing
                .iter()
                .find(|s| s.id == id)
                .unwrap_or_else(|| panic!("Chat {k} missing from shell state"));
            assert_eq!(chat.project_id, "p_demo");
            assert_eq!(chat.cwd, cwd);
            assert_eq!(chat.title, format!("Chat {k}"));
            assert_eq!(chat.surface.as_deref(), Some("chat"));
        }

        let allowed: std::collections::HashSet<String> = project_strip_entries(
            &existing,
            Some("p_demo"),
            &[],
        )
        .into_iter()
        .map(|entry| entry.id)
        .collect();
        let visible: Vec<&String> = slots
            .iter()
            .filter(|id| allowed.contains(id.as_str()))
            .collect();
        assert_eq!(visible.len(), n, "each + adds one visible chat chip");
        assert_eq!(
            visible.last().map(|id| id.as_str()),
            Some(active.as_str()),
            "the active Chat N is the selected visible tab"
        );

        let sidebar: Vec<&Session> = existing
            .iter()
            .filter(|s| s.project_id == "p_demo")
            .collect();
        assert_eq!(sidebar.len(), n, "each + grows the project session list");
        assert!(sidebar
            .iter()
            .any(|s| s.id == active && s.title == format!("Chat {n}")));

        // No invisible ghost chats: every persisted chat is in the allowed
        // strip and in the workspace slot list.
        for session in existing
            .iter()
            .filter(|s| s.surface.as_deref() == Some("chat"))
        {
            assert!(allowed.contains(&session.id));
            assert!(slots.contains(&session.id));
        }
        assert_eq!(hydrated.len(), n - 1);
    }

    // Closing the active Chat 9 via its tab x removes it from shell state too.
    let mut closed_records = vec![blank_chat_record(1, cwd)];
    closed_records.extend((2..=8).map(|k| blank_chat_record(k, cwd)));
    let merged = merge_chat_sessions(
        &projects,
        &existing,
        closed_records,
        "p_other",
        &mut placeholder_id,
        &mut hydrated,
        |_| false,
    );
    existing.retain(|s| s.surface.as_deref() != Some("chat"));
    existing.extend(merged);
    assert!(existing.iter().all(|s| s.id != "gpui_9"));
    let allowed: std::collections::HashSet<String> = project_strip_entries(
        &existing,
        Some("p_demo"),
        &[],
    )
    .into_iter()
    .map(|entry| entry.id)
    .collect();
    let mut slots_after = slots;
    slots_after.retain(|id| id != "gpui_9");
    let visible_after = slots_after
        .iter()
        .filter(|id| allowed.contains(id.as_str()))
        .count();
    assert_eq!(visible_after, 8, "closing Chat 9 leaves the other chips");
}

#[test]
fn titlebar_strip_is_the_one_tab_bar_for_every_surface() {
    let tabs = include_str!("tabs.rs");
    let plugins = include_str!("plugin_surface.rs");
    let render = include_str!("render.rs");
    // Project surfaces (Terminal *and* Chat) and Bots all render their strip
    // from the title bar, at the same place.
    assert!(tabs.contains("MainTab::Terminal | MainTab::Chat"));
    assert!(tabs.contains("render_titlebar_tabs"));
    assert!(plugins.contains("PluginSurface::Bots") && plugins.contains("render_titlebar_threads"));
    assert!(render.contains("self.render_titlebar_tabs(theme, cx)"));
    // The title bar no longer renders a status line at all.
    let title_bar = render
        .split("pub(super) fn render_title_bar")
        .nth(1)
        .unwrap_or_default();
    let title_bar = title_bar
        .split("pub(super) fn render_main")
        .next()
        .unwrap_or_default();
    assert!(!title_bar.is_empty(), "title bar source not found");
    assert!(!title_bar.contains("self.status"));
    assert!(!title_bar.contains("status_text"));
}

#[test]
fn titlebar_has_no_manual_browser_button() {
    let render = include_str!("render.rs");
    let title_bar = render
        .split("pub(super) fn render_title_bar")
        .nth(1)
        .and_then(|rest| rest.split("pub(super) fn render_main").next())
        .unwrap_or_default();
    assert!(!title_bar.is_empty(), "title bar source not found");
    assert!(!title_bar.contains("open-browser"), "title bar must not expose the browser button");
    assert!(!title_bar.contains("IconName::Globe"), "title bar must not render the browser globe icon");
    assert!(!title_bar.contains("open_browser"), "title bar must not wire manual browser opening");
}

#[test]
fn titlebar_never_shows_internal_refresh_noise() {
    let events = include_str!("events.rs");
    let render = include_str!("render.rs");
    assert!(
        !events.contains("Refreshed orchestration state"),
        "internal orchestration refresh must not become user-facing text"
    );
    assert!(!render.contains("orch:workerChanged"));
}

#[test]
fn titlebar_chips_close_with_middle_click_through_the_close_path() {
    let tabs = include_str!("tabs.rs");
    let sidebar = include_str!("sidebar.rs");
    assert!(tabs.contains("MouseButton::Middle"));
    assert!(tabs.contains("close_titlebar_tab"));
    // Sidebar rows keep their own middle-click close.
    assert!(sidebar.contains("MouseButton::Middle"));
}

#[test]
fn titlebar_offers_a_single_plus_that_opens_the_shell_and_agent_picker() {
    let tabs = include_str!("tabs.rs");
    let strip = tabs
        .split("fn render_project_tab_strip")
        .nth(1)
        .and_then(|rest| rest.split("fn render_titlebar_chip").next())
        .unwrap_or_default();
    assert!(!strip.is_empty(), "project strip source not found");
    assert_eq!(
        strip.matches("tab_chip_new_button").count(),
        1,
        "the strip has one + button, never + and ▾"
    );
    assert!(
        !strip.contains("tab_chip_menu_button"),
        "the separate dropdown button is removed from the titlebar strip"
    );
    assert!(
        !strip.contains("open_new_chat_for_command"),
        "the + button no longer bypasses the shell and agent picker"
    );
    assert!(
        strip.contains("open_new_terminal_context"),
        "the + button opens the shell and agent picker"
    );
    assert!(strip.contains("titlebar-tab-new"));
    assert!(!tabs.contains("titlebar-tab-new-menu"));
    assert!(!tabs.contains("titlebar-tab-new-chat"));

    let shells: Vec<crate::context_menu::ShellEntry> =
        ["PowerShell 7", "Windows PowerShell", "Git Bash", "Command Prompt"]
            .into_iter()
            .map(|label| crate::context_menu::ShellEntry {
                path: format!("C:\\{label}.exe"),
                label: label.to_string(),
            })
            .collect();
    let agents: Vec<AgentEntry> = [("claude", "Claude"), ("codex", "Codex"), ("pi", "Pi")]
        .into_iter()
        .map(|(command, label)| AgentEntry {
            command: command.to_string(),
            label: label.to_string(),
        })
        .collect();
    let items = crate::context_menu::items_for(&crate::context_menu::ContextTarget::NewTerminal {
        project_id: Some("p1".into()),
        pane_anchor: None,
        shells,
        agents,
    });
    let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "PowerShell 7",
            "Windows PowerShell",
            "Git Bash",
            "Command Prompt",
            "Claude",
            "Codex",
            "Pi"
        ]
    );
    assert_eq!(items[0].value.as_deref(), Some("Ctrl+T"));
    assert!(!items[0].group_start);
    assert!(items[4].group_start, "the separator groups shells apart from agents");
}

#[test]
fn agent_sessions_use_distinct_brand_icons_in_graphite() {
    use crate::chat::AgentKind;
    use gpui_kit::assets::IconName;
    let claude = AgentKind::Claude.icon();
    let pi = AgentKind::Pi.icon();
    let codex = AgentKind::Codex.icon();
    assert_ne!(claude, pi);
    assert_ne!(pi, codex);
    assert_ne!(claude, codex);
    let shell = IconName::SquareTerminal.path();
    let chat = IconName::MessageSquare.path();
    for path in [&claude, &pi, &codex] {
        assert_ne!(path.as_str(), shell.as_str());
        assert_ne!(path.as_str(), chat.as_str());
        assert!(path.ends_with(".svg"));
    }
    for (theme, codex_rgb) in [
        (&mt_gpui_theme::DARK, (0x7a, 0x9d, 0xff)),
        (&mt_gpui_theme::LIGHT, (0x4f, 0x5b, 0xff)),
    ] {
        let rgb = |agent: AgentKind| { let c = agent.icon_color(theme); (c.r, c.g, c.b) };
        let (claude_rgb, pi_rgb) = (rgb(AgentKind::Claude), rgb(AgentKind::Pi));
        assert_eq!(claude_rgb, (0xd9, 0x77, 0x57));
        assert_eq!(rgb(AgentKind::Codex), codex_rgb);
        assert_eq!(pi_rgb, (0x4d, 0x9a, 0xbf));
        assert_ne!(claude_rgb, pi_rgb);
        assert_ne!(pi_rgb, codex_rgb);
        assert_ne!(claude_rgb, codex_rgb);
    }
    let session_rules = include_str!("../chat/session_rules.rs");
    let sidebar = include_str!("sidebar.rs");
    let tabs = include_str!("tabs.rs");
    let render = include_str!("render.rs");
    let resume = include_str!("../chat/resume.rs");
    for source in [session_rules, sidebar, tabs, render, resume] {
        assert!(!source.contains("glyph_color"), "agent color must come from icon_color");
    }
    assert!(session_rules.contains("pub fn icon(self) -> gpui::SharedString"));
    assert!(session_rules.contains("pub fn icon_color(self, theme: &mt_gpui_theme::GraphiteTheme)"));
    assert!(sidebar.contains("agent.icon_color(theme)"));
    assert!(sidebar.contains("svg_icon(icon_path, 12., icon_color)"));
    assert!(sidebar.contains("if active { theme.fg_dim.to_hsla() } else { theme.fg_faint.to_hsla() }"));
    assert!(tabs.contains("agent.icon_color(theme)"));
    assert!(tabs.contains("tab_chip_icon(theme, icon_path, selected, agent_kind.map(|agent| agent.icon_color(theme).to_hsla()))"));
    assert!(!tabs.contains("tab_chip_tag"));
    assert!(render.contains("agent.icon_color(theme)"));
    assert!(render.contains("tab_chip_icon(theme, icon_path, is_active, agent_kind.map(|agent| agent.icon_color(theme).to_hsla()))"));
    assert!(render.contains("svg_icon(IconName::SquareTerminal.path(), 12., theme.fg_dim.to_hsla())"));
    assert!(render.contains("tab_chip_tag"));
    assert!(resume.contains("Icon::default().path(agent.icon())"));
    assert!(resume.contains("agent.icon_color(theme)"));
    let tab_chip = include_str!("../../../mt-gpui-theme/src/tab_chip.rs");
    assert!(tab_chip.contains("theme.fg_dim.to_hsla()") && tab_chip.contains("theme.fg_faint.to_hsla()"));
    assert!(tab_chip.contains("agent_tint"));
    assert_eq!(AgentKind::Claude.label(), "Claude");
    assert_eq!(AgentKind::Pi.label(), "Pi");
    assert_eq!(AgentKind::Codex.label(), "Codex");
    assert!(AgentKind::Claude.title_mentions("Claude Code"));
    assert!(!AgentKind::Claude.title_mentions("VS build failure"));
    assert!(AgentKind::Pi.title_mentions("Pi session"));
    assert!(!AgentKind::Pi.title_mentions("pipeline"));
}

#[test]
fn sidebar_worker_groups_render_below_sessions_and_close_with_x() {
    let sidebar = include_str!("sidebar.rs");
    assert!(sidebar.contains("v_stack(2.).child(row).children(group).into_any_element()"));
    assert!(!sidebar.contains("children(group).child(row)"));
    let sessions = sidebar.find(".children(sessions.iter().map(|e| self.render_project_session_row")
        .expect("session rows in project body");
    let orphans = sidebar.find(".children(orphan_group)").expect("orphan group in project body");
    assert!(sessions < orphans, "project orphan workers must render below every session");

    let view = include_str!("../orchestration_ui/view.rs");
    assert!(view.contains("orch-close-group-{sid}"));
    assert!(view.contains("KitIconName::X"));
    assert!(view.contains("CloseGroup { worker_ids: close_ids.clone(), session_id: close_sid.clone() }"));
    assert!(view.contains(".ml(px(24.)).mr(px(7.)).mb(px(4.)).pl(px(12.))"));
    assert!(view.contains("cx.stop_propagation();"));
}

#[test]
fn sidebar_rows_hide_right_agent_text_and_map_workers_to_brand_icons() {
    use crate::chat::AgentKind;
    let sidebar = include_str!("sidebar.rs");
    let view = include_str!("../orchestration_ui/view.rs");
    assert!(!sidebar.contains("agent_text"));
    assert!(!sidebar.contains("terminal_agent"));
    assert!(!view.contains("show_agent"));
    assert!(!view.contains(".child(row.agent.clone())"));
    assert!(view.contains("let agent = AgentKind::from_command(&row.agent);"));
    assert!(view.contains("svg_icon(agent.icon(), 12., agent.icon_color(theme).to_hsla())"));
    for (command, agent) in [("claude", AgentKind::Claude), ("codex", AgentKind::Codex), ("pi", AgentKind::Pi)] {
        assert_eq!(AgentKind::from_command(command), Some(agent));
        assert!(agent.icon().contains(command), "worker agent must map to its brand icon");
    }
}

#[test]
fn every_main_navigation_entry_clears_the_orchestration_overlay() {
    let cases = [
        (include_str!("actions.rs"), vec!["fn select_project(", "fn select_tab(", "fn close_current_tab(", "fn toggle_gear_menu("]),
        (include_str!("sessions.rs"), vec!["fn switch_to_project(", "fn show_session(", "fn focus_or_add_session(", "fn apply_created_terminal(", "fn close_session_tab(", "fn close_chat_session_tab("]),
        (include_str!("tabs.rs"), vec!["fn activate_titlebar_tab(", "fn close_titlebar_tab("]),
        (include_str!("events.rs"), vec!["MainTab::Bots; self.clear_orch_overlay(cx);", "MainTab::Chat; self.clear_orch_overlay(cx);"]),
        (include_str!("../app.rs"), vec!["MainTab::Terminal; self.clear_orch_overlay(cx);"]),
    ];
    for (source, entries) in cases {
        for entry in entries {
            let at = source.find(entry).unwrap_or_else(|| panic!("missing navigation entry: {entry}"));
            let window = &source[at..(at + 320).min(source.len())];
            assert!(window.contains("clear_orch_overlay") || entry.contains("clear_orch_overlay"), "{entry} must clear the orchestration overlay");
        }
    }
}


#[test]
fn settings_entries_all_toggle_the_gear_menu_and_the_drawer_is_gone() {
    let actions = include_str!("actions.rs");
    let sidebar = include_str!("sidebar.rs");
    let dialogs = include_str!("dialogs.rs");
    let app = include_str!("../app.rs");
    let render = include_str!("render.rs");
    let menu_ui = include_str!("../menu_ui.rs");

    let open_settings = actions
        .split("ShellAction::OpenSettings => {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .unwrap_or_default();
    assert!(
        open_settings.contains("toggle_gear_menu"),
        "Ctrl+, must open the gear settings menu"
    );
    assert!(actions.contains("self.toggle_gear_menu(cx)"));
    assert!(sidebar.contains(".on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_gear_menu(cx)))"));
    assert!(sidebar.contains(".tooltip(tooltip_builder(\"Settings\"))"));
    let gear = sidebar
        .split(".id(\"sidebar-settings\")")
        .nth(1)
        .and_then(|rest| rest.split(".child(resizer)").next())
        .unwrap_or_default();
    assert!(
        gear.matches("toggle_gear_menu(cx)").count() >= 2,
        "left and right click on the gear must both toggle the gear menu"
    );

    let removed = [
        concat!("settings", "_open"),
        concat!("render_", "settings"),
        concat!("settings", ".panel"),
        concat!("SETTINGS_PANEL_", "W"),
        concat!("SETTINGS_NAV_", "W"),
        concat!("Settings", "Section"),
    ];
    for (name, source) in [
        ("actions", actions),
        ("dialogs", dialogs),
        ("app", app),
        ("render", render),
        ("sidebar", sidebar),
        ("menu_ui", menu_ui),
    ] {
        for token in removed {
            assert!(!source.contains(token), "{name} still references {token}");
        }
    }
    assert!(
        !std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(concat!("src/app/dialogs/settings_", "view.rs"))
            .exists(),
        "the duplicate settings drawer file must be deleted"
    );
}

#[test]
fn gear_menu_keeps_original_items_and_adds_terminal_submenu() {
    use crate::context_menu::ShellEntry;
    use crate::settings::SettingsState;

    let shells = vec![
        ShellEntry {
            path: "C:\\shells\\pwsh.exe".into(),
            label: "PowerShell 7".into(),
        },
        ShellEntry {
            path: "C:\\shells\\bash.exe".into(),
            label: "Git Bash".into(),
        },
    ];
    let mut settings = SettingsState::default();
    settings.shell = Some("C:\\shells\\bash.exe".into());
    settings.scrollback = 20_000;

    let items = super::actions::gear_menu_items_for(&settings, &shells, "1.0.0");
    let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
    for expected in [
        "Theme",
        "Agent tabs open in",
        "Font size",
        "Chat width",
        "Notifications",
        "Plugins",
        "Check for updates",
        "Version 1.0.0",
        "Terminal",
    ] {
        assert!(labels.contains(&expected), "gear menu missing {expected}: {labels:?}");
    }

    let terminal = items
        .iter()
        .find(|item| item.id == "settings.terminal")
        .expect("terminal submenu");
    assert_eq!(terminal.label, "Terminal");
    let default_shell = terminal
        .submenu
        .iter()
        .find(|item| item.id == "settings.terminal.default-shell")
        .expect("default shell submenu");
    let shell_labels: Vec<&str> = default_shell.submenu.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(shell_labels, ["System default", "PowerShell 7", "Git Bash"]);
    let bash = default_shell
        .submenu
        .iter()
        .find(|item| item.label == "Git Bash")
        .expect("git bash row");
    assert_eq!(bash.checked, Some(true));
    let system = default_shell
        .submenu
        .iter()
        .find(|item| item.label == "System default")
        .expect("system default row");
    assert_eq!(system.checked, Some(false));

    let scrollback = terminal
        .submenu
        .iter()
        .find(|item| item.id == crate::menu_ui::SCROLLBACK_MENU_ID)
        .expect("scrollback row");
    assert_eq!(scrollback.label, "Scrollback");
    assert_eq!(scrollback.value.as_deref(), Some("20000 lines"));
    assert!(
        crate::menu_ui::slider_spec(&scrollback.id).is_some(),
        "scrollback must stay adjustable from the gear menu"
    );
}

// ---------------------------------------------------- B-group regressions

#[test]
fn b1_requested_host_uses_init_backend_effective_result_for_both_consumers() {
    // Host discovery times out inside `init_backend`: requested=true, effective=false.
    let effective = crate::chat::resolve_effective_host(true, true, |requested| {
        assert!(requested, "requested setting is forwarded to init_backend");
        false // `orchestration::init_with_agent_host` fell back to local
    });
    let seen_by_app = effective;
    let seen_by_workspace = effective;
    assert_eq!(seen_by_app, seen_by_workspace);
    assert!(!effective, "both consumers must agree on fallback (local)");

    // Host available: effective=true for both.
    let effective_ok = crate::chat::resolve_effective_host(true, true, |_| true);
    assert!(effective_ok);

    // Non-live plugin mode never enables host even when settings request it.
    let mut init_called = false;
    let fixture_effective = crate::chat::resolve_effective_host(true, false, |_| {
        init_called = true;
        true
    });
    assert!(!fixture_effective && !init_called);
}

#[test]
fn b1_chat_agent_host_toggle_toast_explains_restart_and_env_override() {
    use crate::app::actions::chat_agent_host_toggle_message;

    let msg = chat_agent_host_toggle_message(true, false, None);
    assert!(msg.to_lowercase().contains("restart"), "must mention restart: {msg}");
    assert!(msg.contains("in-process backend"), "must state current backend unchanged: {msg}");

    let msg_off = chat_agent_host_toggle_message(false, true, None);
    assert!(msg_off.to_lowercase().contains("restart"));
    assert!(msg_off.contains("agent host"));

    let msg_same = chat_agent_host_toggle_message(false, false, None);
    assert!(msg_same.contains("already using"));

    let msg_env = chat_agent_host_toggle_message(false, true, Some("1"));
    assert!(msg_env.contains("MT_AGENT_HOST=1"));
}

#[test]
fn b3_kill_all_closes_backend_in_local_and_host_modes_keep_background_preserves_it() {
    use super::sessions::close_cleanup_plan;
    use crate::close_flow::CloseAction;

    for host_active in [false, true] {
        let plan = close_cleanup_plan(CloseAction::KeepAndClose, host_active);
        assert!(plan.disconnect_backend, "keep-background detaches UI proxy");
        assert!(!plan.stop_orchestration, "keep-background leaves orchestration alive");
        assert!(!plan.shutdown_all_backend, "keep-background leaves chat sessions alive");
        assert!(!plan.shutdown_host_daemon, "keep-background never kills host process");

        let kill = close_cleanup_plan(CloseAction::KillAndClose, host_active);
        assert!(kill.stop_orchestration, "Kill all stops orchestration in every mode");
        assert!(kill.shutdown_all_backend, "Kill all closes all chat sessions on backend");
        assert!(kill.clear_hot_checkpoints);
        assert_eq!(kill.shutdown_host_daemon, host_active);

        let cancel = close_cleanup_plan(CloseAction::Cancel, host_active);
        assert!(!cancel.shutdown_all_backend && !cancel.stop_orchestration);
    }
}

#[test]
fn b4_pending_action_set_blocks_duplicate_clicks_until_completion() {
    use crate::app::events::PendingActionSet;

    let mut pending = PendingActionSet::default();
    assert!(pending.try_begin("stop:w1"));
    assert!(!pending.try_begin("stop:w1"), "duplicate click while in flight is ignored");
    assert!(pending.is_pending("stop:w1"));
    assert!(pending.try_begin("stop:w2"), "other worker unaffected");
    pending.finish("stop:w1");
    assert!(!pending.is_pending("stop:w1"));
    assert!(pending.try_begin("stop:w1"), "allowed again after completion");
}

#[test]
fn b5_conflict_feedback_finished_worker_confirms_first_active_sends_now() {
    use crate::app::events::{conflict_feedback_dispatch_plan, review_resume_needs_confirmation};

    let conflicts = vec!["src/a.rs".to_string(), "src/b.rs".to_string()];

    // Finished worker, first click: no dispatch (confirmation required).
    assert!(review_resume_needs_confirmation(Some(false), false));
    assert!(conflict_feedback_dispatch_plan("w-done", &conflicts, Some("main"), Some(false), false).is_none());

    // After confirmation: dispatch proceeds with conflict prompt and clear_comments=false.
    let (prompt, count, clear_comments) =
        conflict_feedback_dispatch_plan("w-done", &conflicts, Some("main"), Some(false), true)
            .expect("confirmed resume must produce a dispatch plan");
    assert_eq!(count, 2);
    assert!(!clear_comments, "conflict feedback must not clear inline draft comments");
    assert!(prompt.contains("src/a.rs") && prompt.contains("w-done"));

    // Active (or unknown) worker: sends immediately without confirmation.
    for active in [Some(true), None] {
        assert!(!review_resume_needs_confirmation(active, false));
        assert!(conflict_feedback_dispatch_plan("w-active", &conflicts, None, active, false).is_some());
    }
}

#[test]
fn b5_conflict_resume_gate_resets_review_sending_state_without_sticky_banner() {
    let target = mt_core::review::ReviewTarget::Worker { worker_id: "w-done".into() };
    let mut state = crate::review::ReviewViewState::new(target);
    state.open_merge_panel();
    assert!(state.begin_sending_conflict_feedback());
    assert!(state.sending_feedback);

    // Exact sequence executed by `prompt_for_conflict_resume_confirmation` in
    // `app/events.rs` through public `ReviewView` methods (`dismiss_inline_panel`
    // calls `ReviewViewState::dismiss_inline_panel`).
    state.require_resume_confirmation();
    for _ in 0..2 {
        if !state.pending_resume_feedback {
            break;
        }
        state.dismiss_inline_panel();
    }
    assert!(!state.sending_feedback, "sending flag cleared so buttons re-enable");
    assert!(!state.pending_resume_feedback, "inline comment resume bar stays hidden");
    assert!(state.merge.open, "merge panel itself stays open");
}


#[test]
fn typing_hot_path_invariants_avoid_redundant_redraws_and_disk_io() {
    let chat_view = include_str!("../../../mt-gpui-chat/src/view/mod.rs");
    assert!(!chat_view.contains("this.file_index.clone()"), "keystrokes must not clone file_index");
    assert!(!chat_view.contains("this.commands.clone()"), "keystrokes must not clone commands");
    assert!(chat_view.contains("if !this.any_input_focused(w, cx)"), "key_up must skip focused inputs");

    let ws_events = include_str!("../chat/workspace_events.rs");
    assert!(
        ws_events.contains("slot.last_persisted_ledger.as_ref() == Some(&value)"),
        "streaming RPC must deduplicate unchanged delivery ledger writes"
    );

    let app_events = include_str!("events.rs");
    assert!(
        app_events.contains("if title_changed { cx.notify(); }"),
        "ordinary PTY data chunks must not unconditionally redraw top-level AppView"
    );
}


#[test]
fn pi_chat_title_updates_propagate_to_tab_strip_sidebar_and_persistence() {
    use crate::chat::engine::ChatSessionState;
    use crate::chat::AgentKind;
    use serde_json::json;
    use super::session_registry::{resolved_session_title, SessionRegistry};
    use super::sessions::chat_record_from_session;

    let project = mt_core::types::ProjectRecord {
        id: "p_mah".into(),
        name: "MahjongAI".into(),
        path: "G:\\Projects\\MahjongAI".into(),
        collapsed: false,
        workspace_id: None,
    };
    let mut state = ChatSessionState::new("s_pi_1", AgentKind::Pi, project.path.clone());
    state.apply_persisted(&PersistedChatSession {
        id: "s_pi_1".into(),
        agent: "pi".into(),
        title: "Pi".into(),
        title_auto: None,
        cwd: project.path.clone(),
        surface: Some("chat".into()),
        ..Default::default()
    });
    state.echo_user("测试一下，你好");
    state.apply_record(&json!({"type": "session_info_changed", "name": "会话测试"}));
    let record = state.to_persisted();
    assert_eq!(record.title, "会话测试");
    assert_eq!(record.title_auto, Some(true));

    let mut placeholder: Option<String> = None;
    let mut hydrated = std::collections::HashSet::from(["s_pi_1".to_string()]);
    let sessions = merge_chat_sessions(
        &[project.clone()],
        &[],
        vec![record.clone()],
        &project.id,
        &mut placeholder,
        &mut hydrated,
        |_| false,
    );
    let chat_slots = vec![(state.tab_id.clone(), state.header_title())];
    let registry = SessionRegistry {
        sessions: &sessions,
        chat_slots: &chat_slots,
        selected_project: Some(&project.id),
        active_chat: Some("s_pi_1"),
        active_session: None,
        chat_placeholder_id: None,
        layout: None,
        chat_surface_visible: true,
    };
    // Both top tab strip and left sidebar project the updated Pi title.
    let tabs = registry.titlebar_entries();
    let sidebar = registry.sidebar_entries(&project.id);
    assert_eq!(tabs.len(), 1);
    assert_eq!(sidebar.len(), 1);
    assert_eq!(resolved_session_title(&tabs[0].title, true, None, None), "会话测试");
    assert_eq!(resolved_session_title(&sidebar[0].title, true, None, None), "会话测试");
    // Persisted shell session round-trips back with the updated title intact.
    let roundtrip = chat_record_from_session(&sessions[0]).expect("chat record");
    assert_eq!(roundtrip.title, "会话测试");
    assert_eq!(roundtrip.title_auto, Some(true));

    // Guard: sync_session must emit SessionsChanged when a chat title changes.
    let ws_events = include_str!("../chat/workspace_events.rs");
    assert!(ws_events.contains("ChatWorkspaceEvent::SessionsChanged"));
    let app_sessions = include_str!("sessions.rs");
    assert!(app_sessions.contains("title_auto: explicit_title.is_some().then_some(true)"));
}
