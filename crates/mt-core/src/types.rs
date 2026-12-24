//! The shapes that cross the wire, mirroring `src/shared/types.ts`.
//!
//! Field-for-field the same types, because they are not internal: every one of
//! them is written to `workspace.json`, and the Electron build has to keep reading
//! that file (hard constraint 2 — the two builds run side by side for the length
//! of the migration). `rename_all = "camelCase"` is what makes that true, and it is
//! load-bearing on every struct here.
//!
//! `layout` and `layouts` are deliberately `serde_json::Value`: they are checked
//! for SHAPE only on the way in (`stateFile.ts:52-55` says why — whether a leaf
//! still names a live session is a question only the renderer can answer), so
//! giving them a Rust type would invent a second, stricter validator than the one
//! that owns them.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use multiterminals_protocol::ProgramStatus;

/// Bumped never so far; see `PersistedState::version`.
pub const STATE_VERSION: u32 = 1;

/// The one group a fresh install has, and where a pre-workspace file lands.
/// A fixed id rather than a minted one, because it is the single place in the app
/// a default record is defined (`types.ts:281`).
pub const DEFAULT_WORKSPACE_ID: &str = "w_default";

/// A git worktree belonging to a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Worktree {
    pub path: String,
    /// Branch name, or a short SHA when the worktree is detached.
    pub branch: String,
    /// True for the main worktree — the directory the repo was cloned into.
    pub is_primary: bool,
}

/// A named group of projects in the sidebar. Grouping and collapse only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRecord {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
}

/// Durable project record. This is what gets written to disk.
///
/// Every non-optional field carries `#[serde(default)]` so that a hand-edited or
/// partially-written record degrades to a blank value instead of failing the whole
/// deserialization. `ProjectRecord.id` is the one that matters: a record with no
/// usable id is dropped by `state_file.rs`, and everything else about it is
/// recoverable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRecord {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub collapsed: bool,
    /// The workspace this project is listed in. Optional because every
    /// `workspace.json` written before workspaces existed has none, and because
    /// main mints records without one (`projects:add` takes no argument).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

/// Why a project has no usable worktrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitError {
    /// git ran and positively reported "not a repository".
    NoRepo,
    /// git errored, timed out, or is not installed — we do not know.
    Failed,
}

/// Runtime project = durable record + freshly probed git info.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    #[serde(flatten)]
    pub record: ProjectRecord,
    /// True from the first paint until the first git answer arrives.
    pub git_pending: bool,
    /// False when the folder is not on disk.
    pub exists: bool,
    /// False when the folder exists but is not inside a git repository.
    pub git_ok: bool,
    pub git_error: Option<GitError>,
    pub worktrees: Vec<Worktree>,
}

/// A terminal tab. The pty itself lives in the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub project_id: String,
    /// Working directory the pty was spawned in.
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub title: String,
    /// Absolute shell path for THIS tab. `None` means "whatever the app default
    /// is at spawn time".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Command typed into the shell once it is up — how an agent tab starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The conversation this tab was last having, when this app saw one.
    ///
    /// Written by the renderer's sweep (see `agent_conversations`) while a live claude
    /// is under the tab, and read back by `pty_create` after a daemon death: it is the
    /// only thing that can say WHICH conversation a restored tab was in, because
    /// Claude Code's own record of that lives in a file keyed by a pid that dies with
    /// its process. See `shared/types.ts` for the renderer's half.
    ///
    /// Deliberately NOT part of `command`: the id must never be appended to the launch
    /// line that is persisted and re-run (round 12 deleted `--session-id` for exactly
    /// that), and it is dropped by an older build reading this file (unknown keys are
    /// dropped), which the README's graceful-degradation row records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// The handoff document this tab was started from, when it was.
    ///
    /// A handoff tab is an ordinary agent tab in every other respect — `command` is the
    /// bare agent, which is what lets the sweep and the resume treat it like any other
    /// — and this is the one extra fact it carries. `pty_create` composes the opening
    /// line from it (`handoff::handoff_command`), and prefers `conversation_id` when
    /// the tab has one: the conversation it was having beats re-reading the document it
    /// started from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_doc: Option<String>,
    /// Which face this tab shows: `"tui"` or `"chat"`. Absent means the terminal.
    ///
    /// Only pi tabs ever carry `"chat"`. Read back as-is rather than interpreted
    /// here — main never needs to know which face is up, it just must not drop the
    /// field on the way through (see `src/shared/types.ts` and chat-mode.md §3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    /// Claude's launch-time permission mode, as the renderer last chose it.
    /// Passed through untouched; the renderer owns the allowed values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_permission: Option<String>,
    /// Claude's launch-time model alias or id; absent means the CLI default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_model: Option<String>,
    /// Unsent chat text; the renderer owns its length and lifetime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_draft: Option<String>,
    /// All unsent drafts for the tab, and which one is showing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_drafts: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_draft_index: Option<u32>,
    /// True while the title came from the first chat message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_auto: Option<bool>,
    /// New chat output arrived while the tab was in the background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    /// Provider chosen for a Pi chat (e.g. a custom provider id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_provider: Option<String>,
    /// Reasoning effort chosen for a chat (Codex/Claude).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_effort: Option<String>,
    /// Pi's thinking level at save time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_thinking: Option<String>,
    /// Delivery-ledger snapshot so a restore without the on-disk ledger still
    /// knows what was unresolved or held when the workspace saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_delivery_ledger: Option<serde_json::Value>,
    /// Side-chat marker and ordering ordinal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_ordinal: Option<u32>,
}

/// Which palette the whole app paints in. Two values and no "system": this app has
/// no way to learn that Windows flipped, so a `system` option would be a lie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Dark,
    Light,
}

/// How the close prompt was answered.
///
/// Closing the window has two meanings in this app, and they cannot be undone into
/// each other: the shells can be left running in the daemon for the next launch, or
/// ended now. `Cancel` is here so the page can hand the question back — without it
/// the shell would have already recorded that the close was agreed to, and the next
/// press of the X would skip the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CloseAnswer {
    /// Let go of the daemon and close the window; every terminal keeps running.
    Keep,
    /// End every terminal, then close the window.
    Kill,
    /// Close nothing and ask again on the next X.
    Cancel,
}

impl Theme {
    pub fn from_name(name: &str) -> Option<Theme> {
        match name {
            "dark" => Some(Theme::Dark),
            "light" => Some(Theme::Light),
            _ => None,
        }
    }

    /// The same two strings `from_name` reads back, for the places that need the name
    /// and not the palette: the value the page is told to boot in (`__MT_THEME__`).
    /// Must stay equal to what serde writes, or the
    /// settings file and the pre-paint theme would name different themes.
    pub fn name(self) -> &'static str {
        match self {
            Theme::Dark => "dark",
            Theme::Light => "light",
        }
    }

    /// The window's pre-paint background. Must stay equal to `--canvas` in
    /// style.css and to the xterm background in term.ts, or a cold start flashes
    /// the wrong grey and the terminal reads as a pasted-in rectangle.
    pub fn canvas(self) -> &'static str {
        match self {
            Theme::Dark => "#101114",
            Theme::Light => "#f2f2f4",
        }
    }
}

/// Which face a new agent tab starts on: the chat surface, or the terminal.
///
/// The Rust twin of `Settings.defaultSurface` in types.ts. `Chat` is what this
/// app has always done for a tab started from the `+` menu (docs/chat-mode.md
/// §3, D5); `Tui` starts the agent in its own terminal instead. It is a DEFAULT
/// and nothing more: a tab that already exists keeps the face it was left on
/// (`Session.surface`), and a handoff tab is always a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultSurface {
    Tui,
    Chat,
}

impl DefaultSurface {
    pub fn from_name(name: &str) -> Option<DefaultSurface> {
        match name {
            "tui" => Some(DefaultSurface::Tui),
            "chat" => Some(DefaultSurface::Chat),
            _ => None,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSettings {
    #[serde(default = "default_true")]
    pub bots: bool,
    #[serde(default = "default_true")]
    pub groups: bool,
    #[serde(default = "default_true")]
    pub workflows: bool,
    #[serde(default = "default_true")]
    pub pptx_reviewer: bool,
}

impl Default for PluginSettings {
    fn default() -> Self {
        Self {
            bots: true,
            groups: true,
            workflows: true,
            pptx_reviewer: true,
        }
    }
}

/// Which tone the renderer plays when a tab needs the reader.
///
/// The three named ones are the files in `src/renderer/sounds/` (taken from Orca,
/// MIT — see `NOTICE`), `System` asks Windows for its own notification sound, and
/// `Mute` is the read "no sound, keep the toast".
///
/// A closed set rather than a free string: the value indexes a file in the bundle,
/// and a name with no file would be a silent upgrade — the exact failure this
/// feature exists to end. A file path would also be a filesystem read the renderer
/// has no business doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationSound {
    System,
    Ding,
    TwoTone,
    Bong,
    Mute,
}

impl NotificationSound {
    pub fn from_name(name: &str) -> Option<NotificationSound> {
        match name {
            "system" => Some(NotificationSound::System),
            "ding" => Some(NotificationSound::Ding),
            "two-tone" => Some(NotificationSound::TwoTone),
            "bong" => Some(NotificationSound::Bong),
            "mute" => Some(NotificationSound::Mute),
            _ => None,
        }
    }
}

fn default_sound() -> NotificationSound {
    NotificationSound::Ding
}

/// Older than the field itself, so the default is a function: a `.json` written
/// before notifications existed must load as "on", not as silence.
fn default_volume() -> f64 {
    80.0
}

/// When the OS should say something, and how.
///
/// Two events, two switches, because they are not the same news: a finished turn
/// means "read this when you get a moment", while a blocked agent means "nothing
/// moves until you answer". `desktop` and `flashWindow` are separate from the
/// sound because a flash is silent and a toast is not — and because the taskbar is
/// the only one of the three that a screen share does not show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationSettings {
    /// The master switch. Off means no toast, no sound, no flash.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// An agent finished a turn and went idle.
    #[serde(default = "default_true")]
    pub task_complete: bool,
    /// An agent (or a bot's item) is waiting for the reader to answer or approve.
    #[serde(default = "default_true")]
    pub needs_input: bool,
    /// Show a Windows toast as well as the in-app marks.
    #[serde(default = "default_true")]
    pub desktop: bool,
    /// Flash the taskbar until the window comes to the front.
    #[serde(default = "default_true")]
    pub flash_window: bool,
    #[serde(default = "default_sound")]
    pub sound: NotificationSound,
    /// 0–100, applied by the renderer when it plays the file.
    #[serde(default = "default_volume")]
    pub volume: f64,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            task_complete: true,
            needs_input: true,
            desktop: true,
            flash_window: true,
            sound: NotificationSound::Ding,
            volume: 80.0,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// Absolute path to the shell to spawn. `None` = auto-detect at startup.
    pub shell: Option<String>,
    pub font_size: f64,
    pub scrollback: u32,
    pub sidebar_width: f64,
    /// Whether the sidebar pane is shown. Toggled from the top bar (Ctrl+B).
    pub sidebar_visible: bool,
    pub theme: Theme,
    /// Which face a NEW agent tab starts on. See `DefaultSurface`.
    pub default_surface: DefaultSurface,
    /// How wide the chat transcript's reading column may get, in px, or `None` for
    /// the full pane.
    ///
    /// `None` is the default and what the app did before the gear menu grew a
    /// `Chat width` slider, so an older file that has never heard of this key loads
    /// as the wide behaviour it was written with. Kept as the user left it — a cap
    /// that happens to equal one pane and "no cap" are different answers on another
    /// monitor, which is why "wide" is `None` and not a large number.
    #[serde(default)]
    pub chat_width: Option<f64>,
    /// Built-in runtime plugin toggles.
    #[serde(default)]
    pub plugins: PluginSettings,
    /// What the OS should say when a tab needs the reader, and how loudly.
    ///
    /// Defaulted as a whole, and every field inside it is defaulted too: a file
    /// written before this key existed loads as the noisy-by-default behaviour it
    /// was written with. That direction is the point — an upgrade that quietly
    /// stays silent is the bug this feature exists to fix, and it would be
    /// impossible to notice.
    #[serde(default)]
    pub notifications: NotificationSettings,
    /// Background chat keepalive (`--agent-host`). Enabled by default; set
    /// `MT_AGENT_HOST=0` or this setting to false to force the in-process path.
    #[serde(default)]
    pub chat_agent_host: bool,
}

impl Default for Settings {
    fn default() -> Self {
        // The values `defaultSettings()` in types.ts hands out. A fresh install,
        // a corrupt file and a file written before a key existed all land here.
        Settings {
            shell: None,
            font_size: 14.5,
            scrollback: 10000,
            sidebar_width: 258.0,
            sidebar_visible: true,
            theme: Theme::Dark,
            default_surface: DefaultSurface::Chat,
            chat_width: None,
            plugins: PluginSettings::default(),
            notifications: NotificationSettings::default(),
            chat_agent_host: true,
        }
    }
}

impl Settings {
    pub fn normalized(mut self) -> Self {
        let defaults = Self::default();
        self.font_size = if self.font_size.is_finite() {
            self.font_size.clamp(10.0, 20.0)
        } else {
            defaults.font_size
        };
        self.sidebar_width = if self.sidebar_width.is_finite() {
            self.sidebar_width.clamp(180.0, 640.0)
        } else {
            defaults.sidebar_width
        };
        self.scrollback = self.scrollback.min(100_000);
        // A width the renderer cannot draw is worse than back to wide: it is the
        // difference between a narrow column and an empty chat surface. The bounds
        // are the slider's own (`CHAT_WIDTH_MIN/MAX` in app.ts) exactly, the way
        // `font_size` takes `FONT_SIZE_MIN/MAX`: outside them the menu could not
        // express the value, and the row would describe something other than what
        // is on screen.
        self.chat_width = match self.chat_width {
            Some(width) if width.is_finite() => Some(width.clamp(850.0, 1600.0)),
            _ => None,
        };
        // The slider's bounds, applied here for the same reason as `font_size`'s:
        // a volume the menu cannot express would describe something other than what
        // is on screen. A NaN volume would also reach the player as `NaN * 100`,
        // which every browser treats as "loud", not "quiet".
        self.notifications.volume = if self.notifications.volume.is_finite() {
            self.notifications.volume.clamp(0.0, 100.0)
        } else {
            defaults.notifications.volume
        };
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowBounds {
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale_factor: Option<f64>,
}

impl Default for WindowBounds {
    fn default() -> Self {
        WindowBounds {
            x: None,
            y: None,
            width: 1280.0,
            height: 820.0,
            maximized: false,
            scale_factor: None,
        }
    }
}

/// Everything the workspace file holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedState {
    pub version: u32,
    /// NEVER EMPTY while the app is running: a project with no workspace has
    /// nowhere to be drawn, so an empty array is not a state the sidebar can
    /// render. `load_state_from` enforces that on the way in.
    pub workspaces: Vec<WorkspaceRecord>,
    pub projects: Vec<ProjectRecord>,
    pub sessions: Vec<Session>,
    pub active_project_id: Option<String>,
    pub active_session_id: Option<String>,
    /// The panes on screen. `None` = nothing is arranged yet.
    ///
    /// LEGACY since 2026-09-15: still read, exactly once, to file an existing
    /// arrangement under the projects that own tabs in it (see `readLayouts` in
    /// app.ts). Not written any more; `layouts` is the whole story — the file side of
    /// that is `SavedState` in `state_file.rs`, NOT an attribute here, because the
    /// renderer still needs this key in `boot`'s payload to do the migration.
    pub layout: Option<Value>,
    /// One entry per project that has panes arranged.
    pub layouts: Map<String, Value>,
    pub settings: Settings,
    /// The window's geometry. Main owns it: `save_state` keeps the copy it last
    /// measured and overwrites whatever arrived in the payload (`commands.rs`), so a
    /// client that leaves the key out loses nothing — which is why it may.
    #[serde(default)]
    pub window: WindowBounds,
}

impl Default for PersistedState {
    fn default() -> Self {
        // The Electron main process's `emptyState()`, verbatim. `loadStateFrom` falls
        // back to whatever this hands it, so a fresh install, a corrupt file and a
        // file written before workspaces existed all end up with the same one
        // group.
        PersistedState {
            version: STATE_VERSION,
            workspaces: vec![default_workspace()],
            projects: Vec::new(),
            sessions: Vec::new(),
            active_project_id: None,
            active_session_id: None,
            layout: None,
            layouts: Map::new(),
            settings: Settings::default(),
            window: WindowBounds::default(),
        }
    }
}

pub fn default_workspace() -> WorkspaceRecord {
    WorkspaceRecord {
        id: DEFAULT_WORKSPACE_ID.to_string(),
        name: "default".to_string(),
        collapsed: false,
    }
}

// ---------------------------------------------------------------------------
// The payloads that cross the seam, mirroring src/shared/api.ts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellOption {
    pub path: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentOption {
    /// What gets typed into the shell to start it, e.g. `claude`.
    pub command: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenerOption {
    /// Stable id, sent back verbatim by `openProjectWith`.
    pub id: String,
    pub label: String,
    /// Whether this program can open a FILE, not just a folder.
    pub files: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathStat {
    pub is_directory: bool,
}

/// The whole of what `boot()` answers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootPayload {
    pub state: PersistedState,
    /// This build's version, straight from the package.
    pub version: String,
    /// Non-null while the last workspace write failed, so the window can say so.
    pub state_error: Option<String>,
    pub shells: Vec<ShellOption>,
    pub default_shell: String,
    pub agents: Vec<AgentOption>,
    pub openers: Vec<OpenerOption>,
    /// The user's home directory, for `~/…` paths in terminal output.
    pub home: String,
}

/// What `pty_create` receives.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyCreateRequest {
    pub id: String,
    pub cwd: String,
    pub title: String,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    /// The conversation to bring this tab back into, when the caller has one.
    ///
    /// A REQUEST rather than a fact, which is why it does not share the tab record's
    /// name: `pty_create` composes the resume line itself, from a bare agent command
    /// it already accepted plus this id — the renderer can name an id here, and still
    /// no command of its own. Ignored for anything that is not a bare agent command,
    /// and for an agent whose sessions cannot be named (`agent_session.rs` for claude,
    /// `pi_session.rs` for pi).
    #[serde(default)]
    pub resume_conversation_id: Option<String>,
    /// The handoff document to open the tab on, when it was started from one.
    ///
    /// Same shape of request as `resume_conversation_id`, and the pair is what replaced
    /// the composed line this app used to remember: `handoff::handoff_command` accepts
    /// only a document inside this app's own `handoffs` directory that is really on
    /// disk. Ignored for anything that is not a bare agent command.
    #[serde(default)]
    pub handoff_doc: Option<String>,
    pub cols: u16,
    pub rows: u16,
}

/// One tab `agent_conversations` should answer about: which tab, which agent is
/// supposed to be running in it, and where it lives.
///
/// The agent comes from the renderer, and it is checked against the allowlist there
/// as it is here — the same string that starts the tab is the one the sweep looks for
/// in the process table.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTab {
    pub session_id: String,
    pub command: String,
    pub cwd: String,
}

/// Which conversation a live agent is having, for one tab.
///
/// Absent from the answer means "nothing to say" — no live agent under that tab, no
/// record, or a conversation with no transcript on disk. It never means "forget what
/// you had": a tab whose claude has exited, or whose daemon is gone, must keep the id
/// it was already carrying, which is exactly when that id is worth the most.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConversation {
    pub session_id: String,
    pub conversation_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyCreateResult {
    /// The pty's process id, or `-1` when the spawn failed.
    pub pid: i64,
}

/// What `write_handoff` receives. The session is the one being continued, `agent` is the
/// one the new session will run (checked against the allowlist), and `markdown` is the
/// document itself.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffRequest {
    pub session_id: String,
    pub agent: String,
    pub markdown: String,
}

/// What `write_handoff` answers: where the document went.
///
/// Just the path, because the path is the durable half — the tab keeps it (in
/// `Session.handoff_doc`) and `pty_create` composes the line from it at spawn time. It
/// used to answer with a composed line that main remembered, and that memory died with
/// the process: after a restart the line was no longer recognised and the tab came back
/// as an empty shell (see `handoff.rs`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffResult {
    pub file_path: String,
}

/// What `find_transcript` receives.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptRequest {
    pub session_id: String,
    pub cwd: String,
}

/// Where a conversation's transcript is, plus the two lines worth quoting from it.
///
/// Nothing here is persisted: it is resolved from live state on every ask, because the
/// conversation a process is having is a fact about that process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptRef {
    /// Absolute path of Claude Code's `.jsonl` for this conversation.
    pub path: String,
    /// The last thing the user asked for, and the last thing the agent said. Both are
    /// best-effort: either may be missing, and their absence is not an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_assistant_message: Option<String>,
}

/// One chunk of terminal output, on its way to the page.
///
/// The hot path, and the only payload that crosses the seam on every read. It goes
/// over a `Channel` rather than an event on phase 0.1's measurement (see the shim).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyDataEvent {
    pub id: String,
    pub data: String,
    /// The newest OSC 0/2 window title the daemon has seen from this pty, sent with
    /// the replay and absent on live output — see `PtyDataEvent` in shared/api.ts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_title: Option<String>,
    /// The newest `OSC 7501` report: the snapshot on a replay, or a change on
    /// live output. Interpreted only by the renderer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<ProgramStatus>,
    /// The alternate-screen state: a snapshot on a replay, or a change on live
    /// output. The replay is a suffix, so it usually no longer contains the
    /// `CSI ? 1049 h` that put a full-screen program there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alt_screen: Option<bool>,
    /// This chunk is the attach snapshot, not output produced just now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay: Option<bool>,
}

/// A terminal exiting, pushed to the page on its own event.
///
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyExitEvent {
    pub id: String,
    pub exit_code: i32,
}

/// What a paste should put at the prompt, resolved by the main side.
///
/// There is only ever a string here, and that is not a simplification: a pty
/// carries text and nothing else, so an image reaches a terminal as the path of a
/// file the main side just wrote.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PastePayload {
    pub text: String,
    /// Where it came from. `image` and `file` both mean `text` is a path.
    pub source: &'static str,
}
