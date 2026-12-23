//! Agent title / program-status parsing for the terminal crate.
//!
//! Port of the 0.9.9 renderer's `agent-state.ts` and `program-status.ts`. The
//! terminal view feeds OSC 0/2 titles and OSC 7501 program-status records into
//! [`AgentStatusTracker`] and emits a snapshot so the shell can draw busy arcs,
//! task labels, attention marks and finished bells without re-implementing the
//! rules. All logic here is pure and unit-tested.
//!
//! Signals, most precise first (same order as `sessionBusy` in app.ts):
//! 1. OSC 7501 program status (`working`/`blocked`/`done`/`error`/`idle`/`clear`).
//! 2. OSC title state frame (`◐`/`◑`/braille = busy, `✳` = ready).
//! 3. Output recency, only for agent tabs and only for non-replay output.
//!
//! `blocked` is deliberately not busy: the run stopped and waits on the user.
//! It is exposed as `attention` so the shell can mark the tab needs-input.

/// Longest title this module will look at (matches the renderer's bound).
pub const MAX_TITLE_CHARS: usize = 512;
/// Longest label returned by [`AgentTitleState`] (matches the renderer).
pub const MAX_LABEL_CHARS: usize = 60;
/// How long after the last output a session stays busy (matches app.ts).
pub const BUSY_OUTPUT_MS: u64 = 1200;

fn is_quarter_circle_frame(ch: char) -> bool {
    ('\u{25d0}'..='\u{25d3}').contains(&ch)
}

fn is_braille_frame(ch: char) -> bool {
    ('\u{2800}'..='\u{28ff}').contains(&ch)
}

/// Any spinner frame an agent animates its title with.
pub fn is_spinner_frame(ch: char) -> bool {
    is_braille_frame(ch) || is_quarter_circle_frame(ch)
}

const READY_FRAME: char = '✳';

/// What an agent's OSC title says about its state and task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentTitleState {
    /// The agent says it is working (title starts with a spinner frame).
    pub busy: bool,
    /// The agent says it is ready for input (title starts with `✳`).
    pub ready: bool,
    /// Task description after the state prefix, or `None` when nothing remains.
    pub label: Option<String>,
}

/// Strip a leading state prefix from a title, leaving the task text.
pub fn strip_state_prefix(title: &str) -> String {
    let trimmed = title.trim();
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    if is_spinner_frame(first) || first == READY_FRAME {
        chars.as_str().trim().to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Read one title. Both flags false and a `None` label means "this title says
/// nothing" — the honest answer for a plain shell prompt.
pub fn read_agent_title(title: &str) -> AgentTitleState {
    // Bound before any per-character work: this runs on every OSC 0 a program
    // emits, and a title is program-controlled data.
    let bounded: String = title.chars().take(MAX_TITLE_CHARS).collect();
    let trimmed = bounded.trim();
    let first = trimmed.chars().next();
    let busy = first.is_some_and(is_spinner_frame);
    let ready = first == Some(READY_FRAME);
    let rest = strip_state_prefix(&bounded);
    let label = if rest.is_empty() {
        None
    } else {
        Some(rest.chars().take(MAX_LABEL_CHARS).collect())
    };
    AgentTitleState { busy, ready, label }
}

/// Whether two title states are indistinguishable for repaint purposes.
pub fn same_title_state(a: Option<&AgentTitleState>, b: &AgentTitleState) -> bool {
    match a {
        None => false,
        Some(a) => a.busy == b.busy && a.ready == b.ready && a.label == b.label,
    }
}

const AGENT_BANNERS: &[(&str, &[&str])] = &[
    ("claude", &["Claude Code"]),
    ("codex", &["Codex", "Codex CLI"]),
];

const AGENT_TITLE_PREFIXES: &[(&str, &[&str])] = &[("pi", &["π - ", "pi - "])];

fn agent_title_prefix(command: &str, label: &str) -> Option<&'static str> {
    let prefixes = AGENT_TITLE_PREFIXES
        .iter()
        .find(|(cmd, _)| *cmd == command)
        .map(|(_, prefixes)| *prefixes)?;
    let lower = label.to_lowercase();
    for prefix in prefixes {
        let p = prefix.to_lowercase();
        // `read_agent_title` trims the title, so the empty form is `π -`: the
        // same prefix with its trailing space gone. It still names the agent and
        // then contributes no label at all.
        if lower == p.trim_end() || lower.starts_with(&p) {
            return Some(prefix);
        }
    }
    None
}

/// Whether a raw OSC title is one of pi's own names.
pub fn is_pi_title(label: &str) -> bool {
    agent_title_prefix("pi", label).is_some()
}

/// The agent a session that never named one turns out to be running, read off
/// its published title — or `None` when the title does not say.
pub fn inferred_agent_command(state: &AgentTitleState) -> Option<&'static str> {
    let label = state.label.as_deref()?;
    if state.busy || state.ready {
        let lower = label.to_lowercase();
        for (command, banners) in AGENT_BANNERS {
            if banners.iter().any(|banner| banner.to_lowercase() == lower) {
                return Some(command);
            }
        }
        return None;
    }
    AGENT_TITLE_PREFIXES.iter().map(|(command, _)| command).find(|&command| agent_title_prefix(command, label).is_some()).map(|v| v as _)
}

fn last_segment(path: &str) -> &str {
    path.split(['/', '\\']).rfind(|part| !part.is_empty())
        .unwrap_or("")
}

fn is_drive_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// `管理员:C:\…` / `Administrator:C:\…`: a short non-space prefix before the
/// colon, then a drive path. pwsh publishes this shape when elevated.
fn is_elevated_drive_title(text: &str) -> bool {
    let Some((prefix, rest)) = text.split_once(':') else {
        return false;
    };
    !prefix.is_empty()
        && prefix.chars().count() <= 32
        && !prefix.chars().any(char::is_whitespace)
        && is_drive_path(rest.trim_start())
}

/// True when a published label is the shell's own window title rather than the
/// agent's description of its work.
pub fn is_shell_title(label: &str, command: Option<&str>) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return true;
    }
    if is_drive_path(trimmed) {
        return true;
    }
    if trimmed.starts_with('/') || trimmed.starts_with("\\\\") {
        return true;
    }
    if is_elevated_drive_title(trimmed) {
        return true;
    }
    if let Some(command) = command {
        if trimmed.to_lowercase() == command.to_lowercase() {
            return true;
        }
    }
    false
}

/// Session naming used by the label rules (`useful_label`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionNaming {
    pub title: Option<String>,
    pub cwd: Option<String>,
}

fn is_session_name(label: &str, session: Option<&SessionNaming>) -> bool {
    let trimmed = label.trim().to_lowercase();
    if trimmed.is_empty() {
        return true;
    }
    if let Some(session) = session {
        if let Some(title) = session.title.as_deref() {
            let title = title.trim().to_lowercase();
            if !title.is_empty() && trimmed == title {
                return true;
            }
        }
        if let Some(cwd) = session.cwd.as_deref() {
            let folder = last_segment(cwd).to_lowercase();
            if !folder.is_empty() && trimmed == folder {
                return true;
            }
        }
    }
    false
}

fn title_text(label: &str, prefix: Option<&str>, session: Option<&SessionNaming>) -> String {
    let Some(prefix) = prefix else {
        return label.to_owned();
    };
    let mut rest = label
        .chars()
        .skip(prefix.chars().count())
        .collect::<String>()
        .trim()
        .to_owned();
    let folder = session
        .and_then(|s| s.cwd.as_deref())
        .map(last_segment)
        .unwrap_or("");
    if !folder.is_empty() {
        let suffix = format!(" - {folder}");
        if rest.to_lowercase().ends_with(&suffix.to_lowercase()) {
            let cut = rest.chars().count().saturating_sub(suffix.chars().count());
            rest = rest.chars().take(cut).collect::<String>().trim().to_owned();
        }
    }
    rest
}

/// The label a session should show, given what its title last said.
///
/// `None` means the shell should keep the session's own durable title.
pub fn useful_label(
    state: Option<&AgentTitleState>,
    command: Option<&str>,
    session: Option<&SessionNaming>,
) -> Option<String> {
    let command = command?;
    let label = state?.label.as_deref()?;

    // pi owns a fixed title shape; a repaint from a child it launched must not
    // become its label.
    if command == "pi" && !is_pi_title(label) {
        return None;
    }

    let prefix = agent_title_prefix(command, label);
    let title = title_text(label, prefix, session);
    if title.is_empty() {
        return None;
    }

    // The hosting shell's own window title, repainted between agent frames.
    // Only for agents that publish a bare title; a fixed product prefix already
    // answers the question.
    if prefix.is_none() && is_shell_title(&title, Some(command)) {
        return None;
    }

    // Something in this pty named the window after THIS session.
    if prefix.is_none() && is_session_name(&title, session) {
        return None;
    }

    // The agent's idle banner.
    let Some((_, banners)) = AGENT_BANNERS.iter().find(|(cmd, _)| *cmd == command) else {
        return Some(title);
    };
    let lower = title.to_lowercase();
    if banners.iter().any(|banner| banner.to_lowercase() == lower) {
        return None;
    }
    Some(title)
}

// ---------------------------------------------------------------------------
// OSC 7501 program status
// ---------------------------------------------------------------------------

/// One program-status record (`OSC 7501`), mirroring the protocol's shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatus {
    pub state: String,
    pub app: Option<String>,
    pub kind: Option<String>,
}

const MAX_STATUS_PAYLOAD: usize = 4096;
const MAX_STATUS_TOKEN: usize = 64;

fn bounded_status_token(value: &str, max: usize) -> Option<String> {
    if value.is_empty() || value.len() > max {
        return None;
    }
    if value
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some(value.to_owned())
}

/// Decode an `OSC 7501` payload (`state=working:app=pi:kind=…`).
///
/// `?` is the feature query, never a report. `state` is required; `app` and
/// `kind` are optional allowed pairs; unknown pairs (notably base64 `msg`) are
/// ignored. Values are bounded before being carried around.
pub fn parse_program_status(payload: &str) -> Option<ProgramStatus> {
    if payload.starts_with('?') || payload.len() > MAX_STATUS_PAYLOAD {
        return None;
    }
    let mut state: Option<&str> = None;
    let mut app: Option<&str> = None;
    let mut kind: Option<&str> = None;
    for pair in payload.split(':') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key {
            "state" => state = Some(value),
            "app" => app = Some(value),
            "kind" => kind = Some(value),
            _ => {}
        }
    }
    let state = bounded_status_token(state?, 32)?;
    Some(ProgramStatus {
        state,
        app: app.and_then(|v| bounded_status_token(v, MAX_STATUS_TOKEN)),
        kind: kind.and_then(|v| bounded_status_token(v, MAX_STATUS_TOKEN)),
    })
}

/// What an OSC 7501 state word means for busy: `None` = no opinion.
pub fn program_status_busy(status: Option<&ProgramStatus>) -> Option<bool> {
    let status = status?;
    match status.state.trim().to_lowercase().as_str() {
        "working" => Some(true),
        "blocked" | "done" | "error" | "idle" | "clear" => Some(false),
        _ => None,
    }
}

/// True when a new report says the same thing as the one already held.
pub fn same_program_status(a: Option<&ProgramStatus>, b: &ProgramStatus) -> bool {
    match a {
        None => false,
        Some(a) => a.state == b.state && a.app == b.app && a.kind == b.kind,
    }
}

/// Whether the status is waiting on the reader (`blocked`).
pub fn program_status_blocked(status: Option<&ProgramStatus>) -> bool {
    status.is_some_and(|s| s.state.trim().eq_ignore_ascii_case("blocked"))
}

// ---------------------------------------------------------------------------
// Status tracker
// ---------------------------------------------------------------------------

/// Snapshot emitted for the shell's tab/sidebar badges and notifications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentStatusSnapshot {
    /// The agent is working (busy arc).
    pub busy: bool,
    /// Waiting on the user (`blocked` program status, or chat attention).
    pub attention: bool,
    /// The agent became idle after working while off-screen; cleared by
    /// [`AgentStatusTracker::acknowledge`].
    pub done: bool,
    /// Task label published by the title, when worth showing.
    pub label: Option<String>,
    /// The agent this title/status names (`pi`, `claude`, `codex`), if known.
    pub command: Option<String>,
    /// Latest title state (`busy`/`ready`/label).
    pub title_state: Option<AgentTitleState>,
    /// Latest OSC 7501 report.
    pub program_status: Option<ProgramStatus>,
}

/// Pure state machine combining title, program status and output recency.
///
/// The view supplies `looking_at` (is this tab active and the window focused)
/// on each transition; finished turns while looking at the tab never ring a
/// bell, matching app.ts's `refreshBusy`.
#[derive(Clone, Debug, Default)]
pub struct AgentStatusTracker {
    command: Option<String>,
    inferred: Option<String>,
    title_state: Option<AgentTitleState>,
    program_status: Option<ProgramStatus>,
    output_recently: bool,
    busy: bool,
    attention: bool,
    done: bool,
    label: Option<String>,
    session: SessionNaming,
}

impl AgentStatusTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// The command this tab was launched as (e.g. `Some("pi")`), or `None` for
    /// a plain shell that may infer an agent from its title.
    pub fn set_command(&mut self, command: Option<String>) {
        self.command = command;
    }

    pub fn set_session(&mut self, session: SessionNaming) {
        self.session = session;
        self.label = useful_label(
            self.title_state.as_ref(),
            self.command(),
            Some(&self.session),
        );
    }

    pub fn command(&self) -> Option<&str> {
        self.command.as_deref().or(self.inferred.as_deref())
    }

    pub fn title_state(&self) -> Option<&AgentTitleState> {
        self.title_state.as_ref()
    }

    pub fn program_status(&self) -> Option<&ProgramStatus> {
        self.program_status.as_ref()
    }

    pub fn is_agent(&self) -> bool {
        self.command.is_some() || self.inferred.is_some()
    }

    pub fn snapshot(&self) -> AgentStatusSnapshot {
        AgentStatusSnapshot {
            busy: self.busy,
            attention: self.attention,
            done: self.done,
            label: self.label.clone(),
            command: self.command().map(str::to_owned),
            title_state: self.title_state.clone(),
            program_status: self.program_status.clone(),
        }
    }

    fn compute_busy(&self) -> bool {
        if let Some(from_status) = program_status_busy(self.program_status.as_ref()) {
            return from_status;
        }
        if let Some(title) = &self.title_state {
            if title.busy {
                return true;
            }
            if title.ready {
                return false;
            }
        }
        self.is_agent() && self.output_recently
    }

    fn refresh(&mut self, looking_at: bool) -> bool {
        let was = self.busy;
        let next = self.compute_busy();
        self.busy = next;

        let was_attention = self.attention;
        self.attention = program_status_blocked(self.program_status.as_ref());

        let finished_while_away = was && !next && !looking_at;
        if finished_while_away {
            self.done = true;
        }
        was != next || was_attention != self.attention
    }

    /// Apply a new OSC 0/2 title. Returns `true` when the snapshot changed.
    pub fn note_title(&mut self, title: &str, looking_at: bool) -> bool {
        // A pi tab keeps its identity even when a child repaints the title;
        // pi's own titles are the only ones that become labels for it.
        let next = read_agent_title(title);
        // A pi tab owns a fixed title shape: a child process repainting the
        // shared console title must not replace pi's label (app.ts noteTitle).
        if self.command() == Some("pi") && !is_pi_title(title.trim()) {
            if self.label.is_none() {
                let folder = self
                    .session
                    .cwd
                    .as_deref()
                    .map(last_segment)
                    .unwrap_or("");
                if !folder.is_empty() {
                    self.label = Some(folder.to_owned());
                }
            }
            let busy_changed = self.refresh(looking_at);
            return busy_changed;
        }

        let prev_label = self.label.clone();

        // A session the app did not start as an agent can still turn out to be
        // running one: the title says so before anything else does. Recomputed
        // wholesale, so a later plain title drops the guess (matching app.ts).
        if self.command.is_none() {
            self.inferred = inferred_agent_command(&next).map(str::to_owned);
        }

        let label = useful_label(Some(&next), self.command(), Some(&self.session));
        let state_changed = !same_title_state(self.title_state.as_ref(), &next);
        let label_changed = prev_label != label;

        if state_changed {
            self.title_state = Some(next);
        }
        if label_changed {
            self.label = label;
        }
        let busy_changed = self.refresh(looking_at);
        state_changed || label_changed || busy_changed
    }

    /// Apply an OSC 7501 report. Returns `true` when the snapshot changed.
    pub fn note_program_status(&mut self, status: ProgramStatus, looking_at: bool) -> bool {
        if same_program_status(self.program_status.as_ref(), &status) {
            return false;
        }
        // A pi status is also an identity signal: its title may have been
        // overwritten by a child process (app.ts `view.noteProgramStatus`).
        if self.command.is_none()
            && status
                .app
                .as_deref()
                .is_some_and(|app| app.eq_ignore_ascii_case("pi"))
        {
            self.inferred = Some("pi".to_owned());
        }
        self.program_status = Some(status);
        self.refresh(looking_at);
        true
    }

    /// Output arrived (live, not replay). Only agent tabs count.
    pub fn note_output(&mut self, looking_at: bool) -> bool {
        if !self.is_agent() {
            return false;
        }
        self.output_recently = true;
        self.refresh(looking_at)
    }

    /// Expire the output-recently window after [`BUSY_OUTPUT_MS`].
    pub fn expire_output(&mut self, looking_at: bool) -> bool {
        if !self.output_recently {
            return false;
        }
        self.output_recently = false;
        self.refresh(looking_at)
    }

    /// The user looked at this tab: clear the finished bell.
    pub fn acknowledge(&mut self) -> bool {
        if self.done {
            self.done = false;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_and_ready_frames_are_read_from_the_title() {
        let busy = read_agent_title("◐ Claude Code");
        assert!(busy.busy && !busy.ready);
        assert_eq!(busy.label.as_deref(), Some("Claude Code"));

        let braille = read_agent_title("⠋ Fix the parser");
        assert!(braille.busy);
        assert_eq!(braille.label.as_deref(), Some("Fix the parser"));

        let ready = read_agent_title("✳ Claude Code");
        assert!(!ready.busy && ready.ready);
        assert_eq!(ready.label.as_deref(), Some("Claude Code"));

        let plain = read_agent_title("pwsh");
        assert!(!plain.busy && !plain.ready);
        assert_eq!(plain.label.as_deref(), Some("pwsh"));
    }

    #[test]
    fn state_prefixes_are_stripped_and_labels_bounded() {
        assert_eq!(strip_state_prefix("  ◑ task  "), "task");
        assert_eq!(strip_state_prefix("✳"), "");
        assert_eq!(strip_state_prefix("plain"), "plain");
        let long = format!("◐ {}", "x".repeat(200));
        let state = read_agent_title(&long);
        assert_eq!(state.label.unwrap().chars().count(), MAX_LABEL_CHARS);
        let huge = format!("✳ {}", "y".repeat(MAX_TITLE_CHARS * 2));
        assert!(read_agent_title(&huge).label.unwrap().chars().count() <= MAX_LABEL_CHARS);
    }

    #[test]
    fn pi_titles_are_recognised_only_with_product_prefix() {
        assert!(is_pi_title("π - my session - folder"));
        assert!(is_pi_title("π - folder"));
        assert!(is_pi_title("PI - folder"));
        assert!(is_pi_title("π -"));
        assert!(!is_pi_title("Windows PowerShell"));
        assert!(!is_pi_title("π"));
    }

    #[test]
    fn inferred_agent_comes_from_banners_and_pi_prefix() {
        let claude = read_agent_title("✳ Claude Code");
        assert_eq!(inferred_agent_command(&claude), Some("claude"));
        let busy_claude = read_agent_title("◐ Claude Code");
        assert_eq!(inferred_agent_command(&busy_claude), Some("claude"));
        let pi = read_agent_title("π - folder");
        assert_eq!(inferred_agent_command(&pi), Some("pi"));
        let shell = read_agent_title("C:\\Windows\\System32\\cmd.exe");
        assert_eq!(inferred_agent_command(&shell), None);
        let task = read_agent_title("✳ Fix the parser");
        assert_eq!(inferred_agent_command(&task), None);
    }

    #[test]
    fn shell_window_titles_are_not_task_labels() {
        assert!(is_shell_title("C:\\Program Files\\PowerShell\\pwsh.exe", None));
        assert!(is_shell_title("/usr/bin/zsh", None));
        assert!(is_shell_title("\\\\server\\share", None));
        assert!(is_shell_title("管理员:C:\\Program Files\\pwsh.exe", None));
        assert!(is_shell_title("Administrator:C:/Windows/pwsh.exe", None));
        assert!(is_shell_title("claude", Some("claude")));
        assert!(is_shell_title("   ", None));
        assert!(!is_shell_title("Refactor", Some("claude")));
    }

    #[test]
    fn useful_label_keeps_task_text_and_drops_banners_and_session_names() {
        let naming = SessionNaming {
            title: Some("Codex".into()),
            cwd: Some("C:/projects/DemoApp".into()),
        };
        let claude = read_agent_title("◑ Fix the parser");
        assert_eq!(
            useful_label(Some(&claude), Some("claude"), Some(&naming)).as_deref(),
            Some("Fix the parser")
        );
        let banner = read_agent_title("✳ Claude Code");
        assert_eq!(useful_label(Some(&banner), Some("claude"), Some(&naming)), None);
        let shell = read_agent_title("C:\\Windows\\pwsh.exe");
        assert_eq!(useful_label(Some(&shell), Some("claude"), Some(&naming)), None);
        let folder = read_agent_title("DemoApp");
        assert_eq!(useful_label(Some(&folder), Some("codex"), Some(&naming)), None);
        let same_as_title = read_agent_title("Codex");
        assert_eq!(useful_label(Some(&same_as_title), Some("codex"), Some(&naming)), None);
        assert_eq!(useful_label(Some(&claude), None, Some(&naming)), None);
    }

    #[test]
    fn pi_label_strips_product_prefix_and_folder_suffix() {
        let naming = SessionNaming {
            title: Some("Pi".into()),
            cwd: Some("C:/projects/demo".into()),
        };
        let named = read_agent_title("π - my task - demo");
        assert_eq!(
            useful_label(Some(&named), Some("pi"), Some(&naming)).as_deref(),
            Some("my task")
        );
        let folder_only = read_agent_title("π - demo");
        assert_eq!(
            useful_label(Some(&folder_only), Some("pi"), Some(&naming)).as_deref(),
            Some("demo")
        );
        // A child process repainting PowerShell must not become pi's label.
        let child = read_agent_title("Windows PowerShell");
        assert_eq!(useful_label(Some(&child), Some("pi"), Some(&naming)), None);
        // Pi session named after a pasted Windows path stays a label.
        let pasted = read_agent_title("π - C:\\Users\\x\\paste.png take a look - demo");
        assert_eq!(
            useful_label(Some(&pasted), Some("pi"), Some(&naming)).as_deref(),
            Some("C:\\Users\\x\\paste.png take a look")
        );
    }

    #[test]
    fn program_status_payload_parsing_matches_the_protocol() {
        let working = parse_program_status("state=working:app=pi:kind=tool").unwrap();
        assert_eq!(working.state, "working");
        assert_eq!(working.app.as_deref(), Some("pi"));
        assert_eq!(working.kind.as_deref(), Some("tool"));
        assert_eq!(program_status_busy(Some(&working)), Some(true));

        let blocked = parse_program_status("state=blocked:kind=permission").unwrap();
        assert_eq!(program_status_busy(Some(&blocked)), Some(false));
        assert!(program_status_blocked(Some(&blocked)));

        let done = parse_program_status("state=done").unwrap();
        assert_eq!(program_status_busy(Some(&done)), Some(false));

        let unknown = parse_program_status("state=spinning").unwrap();
        assert_eq!(program_status_busy(Some(&unknown)), None);

        assert_eq!(parse_program_status("?"), None);
        assert_eq!(parse_program_status("?state=working"), None);
        assert_eq!(parse_program_status("app=pi"), None);
        assert_eq!(parse_program_status("state="), None);
        assert_eq!(parse_program_status("state=work ing"), None);
    }

    #[test]
    fn same_program_status_compares_state_app_kind() {
        let a = parse_program_status("state=working:app=pi").unwrap();
        let b = parse_program_status("state=working:app=pi:kind=x").unwrap();
        assert!(same_program_status(Some(&a), &a));
        assert!(!same_program_status(Some(&a), &b));
        assert!(!same_program_status(None, &a));
    }

    #[test]
    fn tracker_program_status_wins_over_title_and_output() {
        let mut t = AgentStatusTracker::new();
        t.set_command(Some("pi".into()));
        t.note_title("π - folder", true);
        t.note_program_status(parse_program_status("state=working:app=pi").unwrap(), true);
        assert!(t.snapshot().busy);
        assert!(!t.snapshot().attention);
        // Ready title cannot override a working program status.
        t.note_title("✳ Claude Code", true);
        assert!(t.snapshot().busy);
        // blocked is not busy but raises attention.
        t.note_program_status(parse_program_status("state=blocked:app=pi").unwrap(), true);
        assert!(!t.snapshot().busy);
        assert!(t.snapshot().attention);
        assert!(!t.snapshot().done, "looking at the tab suppresses the finished bell");
    }

    #[test]
    fn tracker_rings_done_only_when_away_on_busy_to_idle_edge() {
        let mut t = AgentStatusTracker::new();
        t.set_command(Some("claude".into()));
        t.note_title("◐ Building", false);
        assert!(t.snapshot().busy);
        t.note_title("✳ Claude Code", false);
        assert!(!t.snapshot().busy);
        assert!(t.snapshot().done);
        assert!(t.acknowledge());
        assert!(!t.snapshot().done);
        assert!(!t.acknowledge());

        // Looking at the tab suppresses the finished bell.
        t.note_title("◐ Building again", true);
        t.note_title("✳ done", true);
        assert!(!t.snapshot().done);
    }

    #[test]
    fn tracker_infers_agent_and_tracks_output_recency() {
        let mut t = AgentStatusTracker::new();
        // Plain shell output never spins.
        assert!(!t.note_output(true));
        assert!(!t.snapshot().busy);

        t.note_title("◐ Claude Code", true);
        assert_eq!(t.command(), Some("claude"));
        assert!(t.snapshot().busy);

        t.note_title("✳ Claude Code", true);
        assert!(!t.snapshot().busy);

        // Output recency only matters while the title has no ready signal.
        t.set_command(Some("claude".into()));
        t.note_title("plain task", true);
        assert!(t.note_output(true));
        assert!(t.snapshot().busy);
        assert!(!t.note_output(true), "second chunk is not a state change");
        assert!(t.expire_output(true));
        assert!(!t.snapshot().busy);
    }

    #[test]
    fn tracker_pi_label_never_adopts_child_shell_title() {
        let mut t = AgentStatusTracker::new();
        t.set_command(Some("pi".into()));
        t.set_session(SessionNaming {
            title: Some("Pi".into()),
            cwd: Some("C:/work/demo".into()),
        });
        t.note_title("π - my task - demo", true);
        assert_eq!(t.snapshot().label.as_deref(), Some("my task"));
        t.note_title("Windows PowerShell", true);
        assert_eq!(t.snapshot().label.as_deref(), Some("my task"));
    }

    // --- Ported parity tests from tests/test-agent-state.ts & tests/test-program-status.ts ---

    #[test]
    fn spinner_block_boundaries_are_inclusive_and_busy_ready_are_mutually_exclusive() {
        for f in ['\u{25d0}', '\u{25d1}', '\u{25d2}', '\u{25d3}'] {
            assert!(
                read_agent_title(&format!("{f} Claude Code")).busy,
                "U+{:x}",
                f as u32
            );
        }
        for f in ['\u{280b}', '\u{2819}', '\u{2839}', '\u{2838}', '\u{283c}'] {
            assert!(read_agent_title(&format!("{f} Claude Code")).busy);
        }
        // Unseen frames inside the reserved blocks still read as busy.
        assert!(read_agent_title("\u{2805} future frame").busy);
        assert!(read_agent_title("\u{25d1} some new rotation").busy);

        // Inclusive block boundaries.
        assert!(is_spinner_frame('\u{2800}'));
        assert!(is_spinner_frame('\u{28ff}'));
        assert!(is_spinner_frame('\u{25d0}'));
        assert!(is_spinner_frame('\u{25d3}'));
        assert!(!is_spinner_frame('\u{27ff}'));
        assert!(!is_spinner_frame('\u{2900}'));
        assert!(!is_spinner_frame('\u{25cf}'));

        // Busy and ready are mutually exclusive on the first character.
        for title in ["\u{25d0} x", "\u{280b} x", "\u{2733} x"] {
            let s = read_agent_title(title);
            assert!(!(s.busy && s.ready), "{title}");
        }
    }

    #[test]
    fn labels_strip_prefix_consistently_drop_empty_and_bound_huge_titles() {
        assert_eq!(
            read_agent_title("\u{25d1} Single-word ok reply").label.as_deref(),
            Some("Single-word ok reply")
        );
        assert_eq!(
            read_agent_title("\u{2733} Single-word ok reply").label.as_deref(),
            Some("Single-word ok reply")
        );
        for title in [
            "\u{25d0} Task name",
            "\u{280b} Task name",
            "\u{2733} Task name",
            "Task name",
        ] {
            let s = read_agent_title(title);
            assert_eq!(s.label.as_deref(), Some(strip_state_prefix(title).as_str()));
        }
        assert_eq!(
            read_agent_title("Rename occupancy tracking").label.as_deref(),
            Some("Rename occupancy tracking")
        );
        for empty in ["", "   ", "\u{25d0}", "\u{2733} "] {
            assert_eq!(read_agent_title(empty).label, None, "{empty:?}");
        }
        let huge = format!("\u{25d0} {}", "x".repeat(5000));
        let s = read_agent_title(&huge);
        assert!(s.busy);
        assert!(s.label.as_ref().is_some_and(|l| l.chars().count() <= 60));

        let past_bound = format!("\u{280b} {}", "y".repeat(4000));
        assert!(read_agent_title(&past_bound).busy);
    }

    #[test]
    fn banners_are_case_insensitive_closed_list_and_preserve_tasks_opening_with_agent_name() {
        // Busy and idle banners are dropped, including alternate spellings and case variants.
        assert_eq!(useful_label(Some(&read_agent_title("\u{25d0} Claude Code")), Some("claude"), None), None);
        assert_eq!(useful_label(Some(&read_agent_title("\u{2733} Codex CLI")), Some("codex"), None), None);
        assert_eq!(useful_label(Some(&read_agent_title("\u{2733} Codex")), Some("codex"), None), None);
        assert_eq!(useful_label(Some(&read_agent_title("\u{2733} claude code")), Some("claude"), None), None);

        // Tasks opening with the agent name survive.
        assert_eq!(
            useful_label(Some(&read_agent_title("\u{2733} Claude fixes the parser")), Some("claude"), None).as_deref(),
            Some("Claude fixes the parser")
        );
        assert_eq!(
            useful_label(Some(&read_agent_title("\u{25d0} Claude Code is broken")), Some("claude"), None).as_deref(),
            Some("Claude Code is broken")
        );

        // Shell tabs never adopt a label; unknown agents are not assumed to be banners.
        assert_eq!(useful_label(Some(&read_agent_title("physx")), None, None), None);
        assert_eq!(
            useful_label(
                Some(&read_agent_title("C:\\Program Files\\WindowsApps\\Microsoft.PowerShell")),
                None,
                None
            ),
            None
        );
        assert_eq!(
            useful_label(Some(&read_agent_title("\u{25d0} Gemini CLI")), Some("gemini"), None).as_deref(),
            Some("Gemini CLI")
        );
        assert_eq!(useful_label(Some(&read_agent_title("\u{25d0}")), Some("claude"), None), None);
        assert_eq!(useful_label(None, Some("claude"), None), None);
    }

    #[test]
    fn hosting_shell_titles_elevated_paths_and_session_names_follow_oracle_rules() {
        assert_eq!(useful_label(Some(&read_agent_title("claude")), Some("claude"), None), None);
        assert_eq!(useful_label(Some(&read_agent_title("CLAUDE")), Some("claude"), None), None);
        assert_eq!(
            useful_label(
                Some(&read_agent_title("管理员:C:\\Program Files\\WindowsApps\\Microsoft.PowerShell_7.6.6.0_x64__8wekyb3d8bbwe\\pwsh.exe")),
                Some("claude"),
                None
            ),
            None
        );
        assert_eq!(
            useful_label(
                Some(&read_agent_title("Administrator:C:\\Windows\\System32\\WindowsPowerShell")),
                Some("codex"),
                None
            ),
            None
        );
        // Word + colon without a path is a real task, not an elevated console prefix.
        assert_eq!(
            useful_label(Some(&read_agent_title("Parse: three sources")), Some("claude"), None).as_deref(),
            Some("Parse: three sources")
        );
        assert_eq!(useful_label(Some(&read_agent_title("/usr/local/bin/claude")), Some("claude"), None), None);
        assert_eq!(useful_label(Some(&read_agent_title("\\\\server\\share\\claude")), Some("claude"), None), None);

        // One-word task and another agent name survive.
        assert_eq!(
            useful_label(Some(&read_agent_title("Refactor")), Some("claude"), None).as_deref(),
            Some("Refactor")
        );
        assert_eq!(
            useful_label(Some(&read_agent_title("\u{25d0} Refactor")), Some("claude"), None).as_deref(),
            Some("Refactor")
        );
        assert_eq!(
            useful_label(Some(&read_agent_title("Codex")), Some("claude"), None).as_deref(),
            Some("Codex")
        );

        // Session folder and durable title subtract case-insensitively with both separators.
        let win_session = SessionNaming {
            title: Some("Codex".into()),
            cwd: Some("C:\\Users\\x\\AppData\\Local\\Temp\\mt-ui-check\\projects\\DemoApp".into()),
        };
        let posix_session = SessionNaming {
            title: None,
            cwd: Some("/home/x/projects/demoapp".into()),
        };
        assert_eq!(useful_label(Some(&read_agent_title("DemoApp")), Some("codex"), Some(&win_session)), None);
        assert_eq!(useful_label(Some(&read_agent_title("\u{25d0} DemoApp")), Some("codex"), Some(&win_session)), None);
        assert_eq!(useful_label(Some(&read_agent_title("demoapp")), Some("codex"), Some(&win_session)), None);
        assert_eq!(useful_label(Some(&read_agent_title("DemoApp")), Some("codex"), Some(&posix_session)), None);
        assert_eq!(useful_label(Some(&read_agent_title("CODEX")), Some("codex"), Some(&win_session)), None);
        // Without session baseline, the folder word is kept.
        assert_eq!(
            useful_label(Some(&read_agent_title("DemoApp")), Some("codex"), None).as_deref(),
            Some("DemoApp")
        );
    }

    #[test]
    fn same_title_state_detects_state_label_and_none_changes() {
        let busy_a = read_agent_title("\u{25d0} Task");
        let busy_a2 = read_agent_title("\u{25d0} Task");
        let busy_b = read_agent_title("\u{25d0} Task B");
        let ready_a = read_agent_title("\u{2733} Task");
        assert!(same_title_state(Some(&busy_a), &busy_a2));
        assert!(!same_title_state(Some(&busy_a), &busy_b));
        assert!(!same_title_state(Some(&busy_a), &ready_a));
        assert!(!same_title_state(None, &read_agent_title("\u{2733} Claude Code")));
    }

    #[test]
    fn inferred_agent_command_covers_banners_braille_pi_prefix_and_rejections() {
        assert_eq!(inferred_agent_command(&read_agent_title("\u{2733} CLAUDE CODE")), Some("claude"));
        assert_eq!(inferred_agent_command(&read_agent_title("\u{280b} Claude Code")), Some("claude"));
        assert_eq!(inferred_agent_command(&read_agent_title("\u{25d0} Single-word ok reply")), None);
        assert_eq!(inferred_agent_command(&read_agent_title("\u{2733} Claude fixes the parser")), None);
        assert_eq!(inferred_agent_command(&read_agent_title("claude")), None);
        assert_eq!(inferred_agent_command(&read_agent_title("CLAUDE")), None);
        assert_eq!(inferred_agent_command(&read_agent_title("Claude Code")), None);
        assert_eq!(inferred_agent_command(&read_agent_title("\u{25d0}")), None);
        assert_eq!(inferred_agent_command(&read_agent_title("\u{2733} ")), None);

        // Pi product prefix rules.
        assert_eq!(inferred_agent_command(&read_agent_title("\u{03c0} - MultiTerminals")), Some("pi"));
        assert_eq!(inferred_agent_command(&read_agent_title("\u{03c0} - parser fix - MultiTerminals")), Some("pi"));
        assert_eq!(inferred_agent_command(&read_agent_title("PI - MultiTerminals")), Some("pi"));
        assert_eq!(inferred_agent_command(&read_agent_title("pi")), None);
        assert_eq!(inferred_agent_command(&read_agent_title("\u{03c0}")), None);
        assert_eq!(inferred_agent_command(&read_agent_title("\u{03c0} - ")), Some("pi"));
        assert_eq!(inferred_agent_command(&read_agent_title("C:\\\u{03c0}\\project")), None);
        // Framed Claude task starting with pi's prefix stays Claude's task, not pi.
        assert_eq!(inferred_agent_command(&read_agent_title("\u{25d0} \u{03c0} - MultiTerminals")), None);
    }

    #[test]
    fn pi_labels_handle_foreign_folder_shell_repaints_and_posix_pasted_paths() {
        let pi_session = SessionNaming {
            title: Some("Pi".into()),
            cwd: Some("C:\\Users\\alice\\projects\\MultiTerminals".into()),
        };
        assert_eq!(
            useful_label(Some(&read_agent_title("\u{03c0} - elsewhere")), Some("pi"), Some(&pi_session)).as_deref(),
            Some("elsewhere")
        );
        assert_eq!(
            useful_label(Some(&read_agent_title("C:\\Program Files\\PowerShell\\7\\pwsh.exe")), Some("pi"), Some(&pi_session)),
            None
        );
        assert_eq!(
            useful_label(
                Some(&read_agent_title("\u{03c0} - /tmp/shot.png what is wrong here")),
                Some("pi"),
                Some(&pi_session)
            ).as_deref(),
            Some("/tmp/shot.png what is wrong here")
        );
    }

    #[test]
    fn pi_product_name_alone_is_not_a_task_name() {
        let pi_session = SessionNaming {
            title: Some("Pi".into()),
            cwd: Some("C:\\Users\\alice\\projects\\MultiTerminals".into()),
        };
        assert_eq!(
            useful_label(Some(&read_agent_title("\u{03c0} - ")), Some("pi"), Some(&pi_session)),
            None
        );
    }

    #[test]
    fn program_status_oracle_covers_all_states_casing_unknown_and_equality() {
        let status = |state: &str, app: Option<&str>, kind: Option<&str>| ProgramStatus {
            state: state.into(),
            app: app.map(str::to_owned),
            kind: kind.map(str::to_owned),
        };

        assert_eq!(program_status_busy(Some(&status("working", None, None))), Some(true));
        for idle_state in ["done", "error", "idle", "clear"] {
            assert_eq!(
                program_status_busy(Some(&status(idle_state, None, None))),
                Some(false),
                "{idle_state}"
            );
        }
        assert_eq!(
            program_status_busy(Some(&status("blocked", None, Some("permission")))),
            Some(false)
        );
        assert_eq!(program_status_busy(Some(&status(" Working ", None, None))), Some(true));
        assert_eq!(program_status_busy(Some(&status("DONE", None, None))), Some(false));
        assert_eq!(program_status_busy(Some(&status("compacting", None, None))), None);
        assert_eq!(program_status_busy(Some(&status("", None, None))), None);
        assert_eq!(program_status_busy(None), None);

        // same_program_status
        assert!(same_program_status(
            Some(&status("working", Some("pi"), None)),
            &status("working", Some("pi"), None)
        ));
        assert!(!same_program_status(
            Some(&status("working", None, None)),
            &status("done", None, None)
        ));
        assert!(!same_program_status(
            Some(&status("blocked", None, Some("permission"))),
            &status("blocked", None, Some("question"))
        ));
        assert!(!same_program_status(None, &status("idle", None, None)));
    }
}
