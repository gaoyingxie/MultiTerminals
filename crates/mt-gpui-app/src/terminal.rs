//! Terminal session helpers for the GPUI shell.
//!
//! The pure pieces (cwd resolution, tab label, PTY create options, status text)
//! live here so they are unit-testable without a GPUI window. The live wiring
//! between `mt_core::pty_client::PtyClient` and
//! `mt_gpui_terminal::TerminalView` lives in `app.rs`.

use std::path::PathBuf;

use mt_core::pty_client::PtyCreateOptions;
use mt_core::shell::shell_args;

use crate::workspace::SidebarGroup;

/// Daemon session id for the single terminal pane. The daemon reuses a live
/// session under the same id, so a GPUI restart re-attaches to a shell that was
/// left running (replay comes back as data events), matching the Tauri shell.
pub const SESSION_ID: &str = "gpui-main-1";
/// Starting grid before the pane has been laid out and emits its real size.
pub const DEFAULT_COLS: u16 = 120;
pub const DEFAULT_ROWS: u16 = 30;

/// Lifecycle of the terminal session behind the pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalStatus {
    Starting,
    Running { pid: i64 },
    Exited { code: i32 },
    Failed(String),
    /// Smoke/headless dry run: the pane is rendered without launching a shell.
    DryRun(String),
}

impl TerminalStatus {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            TerminalStatus::Exited { .. } | TerminalStatus::Failed(_)
        )
    }

    pub fn is_problem(&self) -> bool {
        self.is_retryable()
    }

    pub fn message(&self) -> String {
        match self {
            TerminalStatus::Starting => "Starting terminal...".to_string(),
            TerminalStatus::Running { pid } => format!("Running (pid {pid})"),
            TerminalStatus::Exited { code } if *code == -1 => {
                "Terminal session lost (terminal daemon disconnected)".to_string()
            }
            TerminalStatus::Exited { code } => format!("Terminal exited (code {code})"),
            TerminalStatus::Failed(message) => format!("Terminal unavailable: {message}"),
            TerminalStatus::DryRun(reason) => reason.clone(),
        }
    }
}

/// Path of the selected project from the sidebar model, if it still exists.
pub fn selected_project_path(groups: &[SidebarGroup], selected: Option<&str>) -> Option<String> {
    let id = selected?;
    groups
        .iter()
        .flat_map(|group| group.projects.iter())
        .find(|project| project.id == id)
        .map(|project| project.path.clone())
}

/// Nearest existing directory at or above `preferred`, mirroring the Tauri
/// `resolve_cwd`: a moved/deleted project still opens its nearest live parent.
pub fn nearest_existing_dir(preferred: &str) -> Option<String> {
    let trimmed = preferred.trim();
    if trimmed.is_empty() {
        return None;
    }
    PathBuf::from(trimmed)
        .ancestors()
        .find(|path| path.is_dir())
        .map(|path| path.to_string_lossy().into_owned())
}

/// The terminal's working directory: the selected project's directory when it
/// is available, otherwise the nearest existing ancestor of `fallback`.
pub fn resolve_terminal_cwd(
    groups: &[SidebarGroup],
    selected: Option<&str>,
    fallback: &str,
) -> String {
    let selected_path = selected_project_path(groups, selected).unwrap_or_default();
    nearest_existing_dir(&selected_path)
        .or_else(|| nearest_existing_dir(fallback))
        .unwrap_or_else(|| fallback.to_string())
}

/// Build the daemon create request from the same parts the Tauri shell uses:
/// shell-specific args come from `mt_core::shell::shell_args` and `command` is
/// never set by the GPUI shell (no renderer-supplied command line).
pub fn build_create_options(
    id: &str,
    cwd: String,
    shell: String,
    cols: u16,
    rows: u16,
) -> PtyCreateOptions {
    let args = shell_args(&shell);
    PtyCreateOptions {
        id: id.to_string(),
        cwd,
        title: "MultiTerminals".to_string(),
        shell,
        args,
        command: None,
        cols: cols.max(1),
        rows: rows.max(1),
    }
}

/// `build_create_options` with the machine's default shell resolved. Call this
/// from a background task: `default_shell` probes PATH/installer locations.
pub fn default_create_options(id: &str, cwd: String, cols: u16, rows: u16) -> PtyCreateOptions {
    build_create_options(id, cwd, mt_core::shell::default_shell(), cols, rows)
}

/// Compose the shell line for an agent tab. Only bare allowlisted agent names
/// (`claude` / `codex` / `pi`) are accepted; resume/handoff lines are composed
/// here from checked ids/documents, never invented by the UI.
pub fn compose_agent_command(
    agent: &str,
    cwd: &str,
    conversation_id: Option<&str>,
    handoff_doc: Option<&str>,
) -> Option<String> {
    let agent = agent.trim();
    if !mt_core::agents::is_known_agent_command(agent) {
        return None;
    }
    if let Some(id) = conversation_id.filter(|id| !id.is_empty()) {
        let home = mt_core::paths::home_dir();
        if let Some(line) = mt_core::agent_session::resume_command(&home, cwd, agent, id)
            .or_else(|| mt_core::pi_session::resume_command(agent, id))
        {
            return Some(line);
        }
    }
    if let Some(doc) = handoff_doc.filter(|doc| !doc.trim().is_empty()) {
        if let Some(line) =
            mt_core::handoff::handoff_command(&mt_core::paths::handoffs_dir(), agent, doc)
        {
            return Some(line);
        }
    }
    Some(agent.to_string())
}

/// Build the daemon create options for a persisted session record: per-tab
/// shell wins over the app setting, then the resolved default shell; cwd falls
/// back to the nearest existing ancestor; command composition goes through the
/// allowlist.
pub fn options_for_session(
    session: &mt_core::types::Session,
    default_shell: &str,
    settings_shell: Option<&str>,
    cols: u16,
    rows: u16,
) -> PtyCreateOptions {
    let cwd = nearest_existing_dir(&session.cwd).unwrap_or_else(mt_core::paths::home_dir);
    let shell = session
        .shell
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| settings_shell.map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or(default_shell)
        .to_string();
    let command = session
        .command
        .as_deref()
        .and_then(|agent| {
            compose_agent_command(
                agent,
                &cwd,
                session.conversation_id.as_deref(),
                session.handoff_doc.as_deref(),
            )
        })
        .map(|line| mt_core::pi_title::with_extension(&line));
    let args = shell_args(&shell);
    PtyCreateOptions {
        id: session.id.clone(),
        cwd,
        title: session.title.clone(),
        shell,
        args,
        command,
        cols: cols.max(1),
        rows: rows.max(1),
    }
}

/// Clamp a grid dimension emitted by the terminal view to what the daemon's
/// wire format carries (`u16`), never zero.
pub fn clamp_dimension(value: usize) -> u16 {
    value.clamp(1, usize::from(u16::MAX)) as u16
}

/// Terminal key/paste bytes are UTF-8 text by the time they reach
/// `PtyClient::write(&str, ...)`; keep valid text exact and replace any stray
/// bytes rather than dropping the input.
pub fn bytes_to_pty_string(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Label for the Terminal tab: the OSC title when the program published one,
/// otherwise the plain tab name. Long titles are clipped so the tab bar does
/// not get pushed off screen.
pub fn terminal_tab_label(base: &str, title: Option<&str>) -> String {
    match title.map(str::trim).filter(|title| !title.is_empty()) {
        Some(title) => format!("{base} · {}", truncate_chars(title, 48)),
        None => base.to_string(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut shortened: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    shortened.push('…');
    shortened
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_workspace_model::workspaces::{
        ProjectRecord as ModelProject, WorkspaceRecord as ModelWorkspace,
    };
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-terminal-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn groups_with(project_id: &str, project_path: &str) -> Vec<SidebarGroup> {
        vec![SidebarGroup {
            workspace: ModelWorkspace {
                id: "w_a".into(),
                name: "Alpha".into(),
                collapsed: false,
            },
            projects: vec![ModelProject {
                id: project_id.into(),
                name: "Project".into(),
                path: project_path.into(),
                collapsed: false,
                workspace_id: Some("w_a".into()),
            }],
        }]
    }

    #[test]
    fn nearest_existing_dir_walks_up_to_a_live_directory() {
        let dir = temp_dir("nearest");
        let missing = dir.join("gone").join("deeper");
        assert_eq!(
            nearest_existing_dir(&missing.to_string_lossy()),
            Some(dir.to_string_lossy().into_owned())
        );
        assert_eq!(nearest_existing_dir(""), None);
        assert_eq!(nearest_existing_dir("   "), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cwd_prefers_the_selected_project_then_the_fallback() {
        let project_dir = temp_dir("project");
        let fallback_dir = temp_dir("fallback");
        let groups = groups_with("p_1", &project_dir.to_string_lossy());
        assert_eq!(
            resolve_terminal_cwd(&groups, Some("p_1"), &fallback_dir.to_string_lossy()),
            project_dir.to_string_lossy()
        );
        // Unknown selection falls back to the provided fallback directory.
        assert_eq!(
            resolve_terminal_cwd(&groups, Some("p_gone"), &fallback_dir.to_string_lossy()),
            fallback_dir.to_string_lossy()
        );
        // Empty project path is not a usable cwd either.
        let empty = groups_with("p_1", "");
        assert_eq!(
            resolve_terminal_cwd(&empty, Some("p_1"), &fallback_dir.to_string_lossy()),
            fallback_dir.to_string_lossy()
        );
        assert_eq!(
            selected_project_path(&groups, Some("p_1")),
            Some(project_dir.to_string_lossy().into_owned())
        );
        assert_eq!(selected_project_path(&groups, None), None);
        let _ = fs::remove_dir_all(&project_dir);
        let _ = fs::remove_dir_all(&fallback_dir);
    }

    #[test]
    fn create_options_use_shell_args_and_never_a_command() {
        let opts = build_create_options(
            SESSION_ID,
            "C:\\demo".to_string(),
            "C:\\Windows\\System32\\cmd.exe".to_string(),
            0,
            30,
        );
        assert_eq!(opts.id, SESSION_ID);
        assert_eq!(opts.cwd, "C:\\demo");
        assert_eq!(opts.title, "MultiTerminals");
        assert_eq!(opts.args, vec!["/k", "chcp 65001>nul"]);
        assert!(opts.command.is_none());
        assert_eq!(opts.cols, 1, "zero columns are clamped to one");
        assert_eq!(opts.rows, 30);
    }

    #[test]
    fn default_create_options_resolve_a_shell_and_its_args() {
        let opts = default_create_options(SESSION_ID, "C:\\demo".to_string(), 120, 30);
        assert!(!opts.shell.trim().is_empty());
        assert_eq!(opts.args, shell_args(&opts.shell));
        assert_eq!((opts.cols, opts.rows), (120, 30));
    }

    #[test]
    fn grid_dimensions_are_clamped_for_the_wire() {
        assert_eq!(clamp_dimension(0), 1);
        assert_eq!(clamp_dimension(1), 1);
        assert_eq!(clamp_dimension(120), 120);
        assert_eq!(clamp_dimension(usize::MAX), u16::MAX);
    }

    #[test]
    fn input_bytes_round_trip_as_pty_text() {
        assert_eq!(bytes_to_pty_string("hi 中文".as_bytes()), "hi 中文");
        assert_eq!(bytes_to_pty_string(b"\x03"), "\x03");
        assert_eq!(bytes_to_pty_string(&[0xff, b'a']), "\u{fffd}a");
    }

    #[test]
    fn tab_label_follows_the_osc_title_and_is_clipped() {
        assert_eq!(terminal_tab_label("Terminal", None), "Terminal");
        assert_eq!(terminal_tab_label("Terminal", Some("   ")), "Terminal");
        assert_eq!(
            terminal_tab_label("Terminal", Some("  pwsh  ")),
            "Terminal · pwsh"
        );
        let long = "x".repeat(80);
        let clipped = terminal_tab_label("Terminal", Some(&long));
        let title_part = clipped.strip_prefix("Terminal · ").unwrap();
        assert_eq!(title_part.chars().count(), 48);
        assert!(title_part.ends_with('…'));
    }

    #[test]
    fn status_text_and_retry_affordance_cover_each_outcome() {
        assert!(TerminalStatus::Starting.message().contains("Starting"));
        assert!(!TerminalStatus::Starting.is_retryable());
        let running = TerminalStatus::Running { pid: 42 };
        assert!(running.message().contains("42"));
        assert!(!running.is_retryable());

        let lost = TerminalStatus::Exited { code: -1 };
        assert!(lost.message().contains("lost"));
        assert!(lost.is_retryable() && lost.is_problem());

        let exited = TerminalStatus::Exited { code: 7 };
        assert!(exited.message().contains("code 7"));

        let failed = TerminalStatus::Failed("no daemon".into());
        assert!(failed.message().contains("no daemon"));
        assert!(failed.is_retryable());

        let dry = TerminalStatus::DryRun("smoke".into());
        assert_eq!(dry.message(), "smoke");
        assert!(!dry.is_retryable());

    }

    #[test]
    fn options_for_session_wraps_pi_with_extension_and_falls_back_missing_drive_to_home() {
        // P0-4 + P1-14 regressions.
        let pi_session = mt_core::types::Session {
            id: "s_pi".into(),
            project_id: "p_1".into(),
            cwd: "Q:\\nonexistent\\drive\\dir".into(),
            title: "Pi".into(),
            shell: None,
            command: Some("pi".into()),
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
        let opts = options_for_session(&pi_session, "pwsh.exe", None, 80, 24);
        assert_eq!(opts.cwd, mt_core::paths::home_dir());
        let cmd = opts.command.expect("pi command");
        assert!(cmd.contains("-e \""), "expected pi -e extension: {cmd}");
        assert!(cmd.contains("mt-ext-tab.ts"), "expected mt-ext-tab.ts: {cmd}");

        let mut claude_session = pi_session;
        claude_session.command = Some("claude".into());
        let claude_opts = options_for_session(&claude_session, "pwsh.exe", None, 80, 24);
        assert_eq!(claude_opts.command.as_deref(), Some("claude"));
    }
}
