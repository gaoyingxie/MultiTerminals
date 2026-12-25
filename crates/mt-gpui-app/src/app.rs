//! The GPUI window shell.
//!
//! Window layout:
//!
//! ```text
//! ┌ TitleBar (drag region + Menu/Settings buttons + window controls) ┐
//! ├ Sidebar (workspace groups + Bots/Groups) ┬ Main (Terminal/Chat/Bots/Groups tabs) ┤
//! └───────────────────────────────────────────┴──────────────────────────┘
//! ```
//!
//! Settings live in the gear menu at the bottom left. Terminal, Chat, Bots,
//! Groups and Workflows render their real views from their own crates.
//!
//! Shell parity is wired here through `mt-gpui-shell`: persisted settings
//! (`persist`/`settings`), attention notifications (`notify`), update checks
//! (`updates`), menus/shortcuts (`actions`), and window title/platform info.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    div, point, px, size, Bounds, ClickEvent, Context, ElementId, Entity,
    ExternalPaths, Focusable, IntoElement, Render, SharedString, Subscription, Window,
    WindowBounds,
};
use mt_gpui_ui::{h_stack, Button, IconButton};
use mt_gpui_theme::gpui_compat::{
    colored_icon, new_input_state, open_root_window, run_app, titlebar_window_options, InputEvent,
    InputState, KitIconName as IconName, TitlebarWindowSpec,
};
use mt_core::pty_client::{PtyClient, PtyEvent};
use mt_core::types::TranscriptRef;
use mt_gpui_bots::BotsViewEvent;
use mt_gpui_shell::update::{UpdateController, UpdatePhase};
use mt_gpui_shell::window::window_title;
use mt_gpui_terminal::{
    AgentStatusSnapshot, LinkOpenEditor,
    TerminalView,
};
use mt_gpui_theme::{apply_theme, GraphiteTheme};
use mt_gpui_visual::{VisualPreviewRequest, VisualTheme};
use mt_gpui_chat::model::continuation::{
    ContinuationMode, ContinuationSource,
};
use mt_workspace_model::layout::{
    self as pane_layout, PaneDir, PaneLayout,
};

use crate::bridge::TokioBridge;
use crate::chat::{AgentKind, ChatWorkspace, ChatWorkspaceEvent};
use crate::close_flow::{
    self, CloseController, ClosePrompt, SingleInstanceOutcome,
};
use crate::context_menu::{
    ContextTarget, OpenerEntry, ShellEntry,
};
use crate::git_meta::{GitMeta, GitMetaCache};
use crate::host_events::{self, HostNotice};
use crate::menu_ui::MenuNav;
use crate::notify::AttentionTracker;
use crate::orchestration_ui::{
    OrchestrationHostUpdate, OrchestrationUi,
    OrchestrationUiEvent,
};
use crate::persist::{startup_workspace_path, SettingsPersistence};
use crate::platform::GpuiPlatform;
use crate::plugins::{build_plugin_backends, headless_requested, plugin_mode, PluginMode};
use crate::project_layouts;
use crate::review::{ReviewOutcome, ReviewView, ReviewViewEvent};
use crate::settings::{
    AppTheme, SettingsState,
};
use crate::terminal::{
    resolve_terminal_cwd,
    TerminalStatus,
};
use crate::updates::{self, UpdateCommand};
use crate::window_state;
use crate::workspace::{
    load_default_workspace, load_workspace, selected_project_name, sidebar_groups, LoadedWorkspace, SidebarGroup,
};

mod actions;
mod assets;
mod browser_pick;
mod pptx_reviewer;
mod dialogs;
mod events;
mod plugin_surface;
mod render;
pub(crate) mod session_registry;
mod sessions;
mod sidebar;
mod tabs;
mod win_icon;

/// The main pane surfaces. Plugin surfaces (Bots, Groups, Workflows) each have
/// one `MainTab` variant, one sidebar nav entry and one entity field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MainTab {
    Terminal,
    Chat,
    Bots,
    Groups,
    Workflows,
}

impl MainTab {
    pub const ALL: [MainTab; 5] = [
        MainTab::Terminal,
        MainTab::Chat,
        MainTab::Bots,
        MainTab::Groups,
        MainTab::Workflows,
    ];

    /// Plugin surfaces exposed in the sidebar's PLUGINS section.
    pub const PLUGIN_TABS: [MainTab; 3] = [MainTab::Bots, MainTab::Groups, MainTab::Workflows];

    pub fn label(self) -> &'static str {
        match self {
            MainTab::Terminal => "Terminal",
            MainTab::Chat => "Chat",
            MainTab::Bots => "Bots",
            MainTab::Groups => "Groups",
            MainTab::Workflows => "Workflows",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            MainTab::Terminal => "terminal",
            MainTab::Chat => "chat",
            MainTab::Bots => "bots",
            MainTab::Groups => "groups",
            MainTab::Workflows => "workflows",
        }
    }

    pub fn tab_button_id(self) -> String {
        format!("tab-{}", self.key())
    }

    pub fn sidebar_nav_id(self) -> String {
        format!("sidebar-nav-{}", self.key())
    }

    pub fn placeholder_title(self) -> &'static str { self.label() }

    pub fn placeholder_body(self) -> &'static str {
        match self {
            MainTab::Terminal => "Interactive terminal",
            MainTab::Chat => "Chat workspace",
            MainTab::Bots => "Local resident bots",
            MainTab::Groups => "Bot group conversations",
            MainTab::Workflows => "Workflow pipelines",
        }
    }
}

/// Dev-only E2E screenshot hook: initial tab override via `MT_GPUI_E2E_TAB`
/// (`terminal|chat|bots|groups|workflows`; `settings` means Terminal + panel).
/// Returns `None` when unset so production startup restores `activeSessionId`.
fn e2e_start_tab() -> Option<MainTab> {
    let raw = std::env::var("MT_GPUI_E2E_TAB").ok()?;
    let key = raw.trim().to_ascii_lowercase();
    if key == "settings" { return Some(MainTab::Terminal); }
    MainTab::ALL.into_iter().find(|tab| tab.key() == key)
}

/// Dev-only E2E screenshot hook: spawn a headless worker RPC process for the
/// fixture Task Thread so opening that tab exercises the live-reattach path.
/// Value format: `tab_id|worker_id|session_id|cwd` (all `|`-free).
fn e2e_headless_worker_request() -> Option<(String, String, String, String)> {
    let raw = std::env::var("MT_GPUI_E2E_HEADLESS_WORKER").ok()?;
    let mut parts = raw.trim().split('|');
    let tab_id = parts.next()?.trim().to_string();
    let worker_id = parts.next()?.trim().to_string();
    let session_id = parts.next()?.trim().to_string();
    let cwd = parts.next()?.trim().to_string();
    if tab_id.is_empty() || worker_id.is_empty() || session_id.is_empty() || cwd.is_empty() {
        return None;
    }
    Some((tab_id, worker_id, session_id, cwd))
}

/// Dev-only E2E screenshot hook: auto-open one Bots thread after the fixture
/// backend has loaded. Value format: `bot_id|session_id` where `session_id`
/// matches the thread record id or conversation id.
fn e2e_open_bot_thread_request() -> Option<(String, String)> {
    let raw = std::env::var("MT_GPUI_E2E_OPEN_BOT_THREAD").ok()?;
    let (bot_id, session_id) = raw.trim().split_once('|')?;
    let bot_id = bot_id.trim().to_string();
    let session_id = session_id.trim().to_string();
    if bot_id.is_empty() || session_id.is_empty() {
        return None;
    }
    Some((bot_id, session_id))
}

/// Dev-only E2E screenshot hook: open the gear settings menu after first paint.
fn e2e_gear_menu_open() -> bool {
    let tab = std::env::var("MT_GPUI_E2E_TAB")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    tab == "settings"
        || std::env::var("MT_GPUI_E2E_SETTINGS")
            .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
            .unwrap_or(false)
}

/// Dev-only E2E switches (`MT_GPUI_E2E_CHAT_DEMO`, `MT_GPUI_E2E_CHAT_SHEET`,
/// `MT_GPUI_E2E_VISUAL`). Unset/false for every production launch.
fn e2e_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false)
}

/// Static inline HTML for the Plan B preview-window E2E screenshot: a
/// self-contained release dashboard with an SVG chart and a JS counter that
/// proves the native WebView2 document actually loaded and runs scripts.
fn e2e_visual_html() -> &'static str {
    r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>E2E Visual Preview</title>
<style>
  * { box-sizing: border-box; }
  body { margin:0; padding:26px 30px; font-family: "Segoe UI", system-ui, sans-serif; background:#0f141b; color:#e6edf3; }
  .eyebrow { margin:0 0 6px; font-size:11px; letter-spacing:.14em; color:#7dd3fc; font-weight:700; }
  h1 { margin:0; font-size:28px; font-weight:650; letter-spacing:-.02em; }
  .sub { margin:6px 0 0; color:#9fb0c3; font-size:13px; }
  .badge { display:inline-block; padding:5px 10px; border-radius:999px; background:#123326; border:1px solid #1f6b44; color:#6ee7a8; font-size:11px; font-weight:700; letter-spacing:.08em; }
  .hero { display:flex; justify-content:space-between; align-items:flex-start; margin-bottom:20px; }
  .cards { display:grid; grid-template-columns:repeat(3, 1fr); gap:12px; margin-bottom:18px; }
  .card { background:#171f29; border:1px solid #263241; border-radius:10px; padding:14px 16px; }
  .card .k { color:#8fa3b8; font-size:11px; text-transform:uppercase; letter-spacing:.08em; }
  .card .v { margin-top:5px; font-size:24px; font-weight:650; }
  .good { color:#6ee7a8; font-size:12px; margin-top:4px; }
  .panel { background:#171f29; border:1px solid #263241; border-radius:10px; padding:16px 18px; margin-bottom:16px; }
  .panel h2 { margin:0 0 10px; font-size:13px; color:#b6c5d6; font-weight:600; text-transform:uppercase; letter-spacing:.08em; }
  svg { width:100%; height:190px; display:block; }
  table { width:100%; border-collapse:collapse; font-size:13px; }
  th, td { text-align:left; padding:7px 8px; border-bottom:1px solid #263241; }
  th { color:#8fa3b8; font-weight:600; font-size:11px; text-transform:uppercase; letter-spacing:.08em; }
  .actions { display:flex; align-items:center; gap:12px; }
  button { background:#2563eb; color:white; border:0; border-radius:7px; padding:8px 14px; font-weight:600; cursor:pointer; }
  button:hover { background:#3b82f6; }
  #status { color:#6ee7a8; font-size:13px; font-weight:600; }
</style></head>
<body>
  <div class="hero">
    <div>
      <p class="eyebrow">MULTITERMINALS · GPUI 1.0.0</p>
      <h1>Latency by region</h1>
      <p class="sub">Plan B Visual Preview · static summary card opens this single reusable window</p>
    </div>
    <span class="badge">WEBVIEW2 LIVE</span>
  </div>
  <div class="cards">
    <div class="card"><div class="k">p50 latency</div><div class="v">42 ms</div><div class="good">▼ 18% vs baseline</div></div>
    <div class="card"><div class="k">p95 latency</div><div class="v">118 ms</div><div class="good">within 150 ms gate</div></div>
    <div class="card"><div class="k">Error rate</div><div class="v">0.04 %</div><div class="good">all regions healthy</div></div>
  </div>
  <div class="panel">
    <h2>p95 latency by region (ms)</h2>
    <svg viewBox="0 0 760 190" role="img" aria-label="Latency bars">
      <line x1="60" y1="160" x2="740" y2="160" stroke="#35465a" stroke-width="1"/>
      <line x1="60" y1="105" x2="740" y2="105" stroke="#263241" stroke-width="1" stroke-dasharray="4 4"/>
      <line x1="60" y1="50" x2="740" y2="50" stroke="#263241" stroke-width="1" stroke-dasharray="4 4"/>
      <rect x="95" y="62" width="82" height="98" rx="5" fill="#38bdf8"/>
      <rect x="235" y="78" width="82" height="82" rx="5" fill="#60a5fa"/>
      <rect x="375" y="55" width="82" height="105" rx="5" fill="#818cf8"/>
      <rect x="515" y="88" width="82" height="72" rx="5" fill="#34d399"/>
      <rect x="655" y="118" width="60" height="42" rx="5" fill="#6ee7a8"/>
      <text x="136" y="180" fill="#9fb0c3" font-size="12" text-anchor="middle">us-east-1</text>
      <text x="276" y="180" fill="#9fb0c3" font-size="12" text-anchor="middle">us-west-2</text>
      <text x="416" y="180" fill="#9fb0c3" font-size="12" text-anchor="middle">eu-central</text>
      <text x="556" y="180" fill="#9fb0c3" font-size="12" text-anchor="middle">ap-south</text>
      <text x="685" y="180" fill="#9fb0c3" font-size="12" text-anchor="middle">ap-east</text>
    </svg>
  </div>
  <div class="panel">
    <h2>Release check</h2>
    <div class="actions">
      <button id="run" onclick="runCheck()">Run check</button>
      <span id="status">initializing…</span>
    </div>
  </div>
  <script>
    let clicks = 0;
    function runCheck() { clicks += 1; document.getElementById('status').textContent = 'WebView2 interactive check passed (' + clicks + ')'; }
    window.addEventListener('DOMContentLoaded', function () {
      document.getElementById('status').textContent = 'WebView2 interactive: ready';
      window.ipc && window.ipc.postMessage(JSON.stringify({ type: 'ready' }));
    });
  </script>
</body></html>"##
}

/// Messages tokio tasks send back to the UI thread through the bridge.
#[derive(Debug, Clone, PartialEq)]
pub enum AppMessage {
    Status(String),
    TerminalCreated(Result<i64, String>),
    /// One terminal spawn finished; carries the session id it belongs to.
    TerminalCreatedFor {
        session_id: String,
        result: Result<i64, String>,
    },
    /// A background git probe answered for a project.
    GitMeta { project_id: String, meta: GitMeta },
    /// Installed agent CLIs, listed off the UI thread.
    Agents(Vec<AgentEntry>),
    /// The folder picker returned (Ok) or failed (Err).
    ProjectsPicked(Result<Vec<String>, String>),
    /// A second launch asked this instance to come forward.
    ActivateWindow,
    /// A desktop toast was clicked; the payload is the attention wire key.
    NoticeActivated(String),
    /// The update worker finished one command and reports the new phase.
    UpdatePhase(UpdatePhase),
    /// Detected shells / openers for the + and project menus.
    Shells(Vec<ShellEntry>),
    Openers(Vec<OpenerEntry>),
    /// Type-classified host event from the process-wide bridge channel.
    HostNotice(HostNotice),
    /// One app-owned event from the embedded Bots view (chat open, takeover,
    /// reveal path, toast, attention edge, worker action).
    BotsEvent(BotsViewEvent),
    /// Background transcript lookup finished for a terminal handoff.
    ContinuationTranscript {
        session_id: String,
        source: ContinuationSource,
        transcript: Option<TranscriptRef>,
    },
    /// Live agent terminals answered with the conversation each one is having.
    AgentConversations(Vec<(String, String)>),
    /// Parsed orchestration host event applied to the orchestration UI store.
    OrchUpdate(OrchestrationHostUpdate),
    /// A background orchestration operation finished with its typed result.
    OrchOutcome(Box<OrchOutcome>),
    /// Background code review snapshot or single-file diff finished.
    ReviewOutcome(Box<ReviewOutcome>),
    /// Daemon-published titles fetched off the UI thread.
    PtyTitles(Vec<(String, String, Option<mt_gpui_terminal::agent_state::ProgramStatus>)>),
    /// Cached file-capable editors for terminal link panels (fetched off UI thread).
    FileOpeners(Vec<LinkOpenEditor>),
    /// Result of an async debounced `workspace.json` save.
    SaveResult(Result<(), String>),
    /// Background link/file open or reveal completed with status text.
    LinkOpened(String),
    /// Background terminal close finished stopping orchestration workers.
    ClosedTerminalStopped { title: String, stopped: usize },
    /// A Chat tab finished closing its RPC process and can reopen as a terminal.
    ChatTerminalReady {
        session_id: String,
        project_id: String,
        cwd: String,
        title: String,
        command: String,
        conversation_id: Option<String>,
    },
    /// A browser Design Mode element pick (PNG screenshot + Markdown context)
    /// ready to inject into the active Chat composer.
    BrowserElementPick(Box<mt_gpui_browser::BrowserElementPick>),
    /// The Presentation Reviewer file dialog returned a path (or cancelled).
    PptxPicked(Option<std::path::PathBuf>),
    /// Incoming editor RPC request from the Presentation Reviewer window.
    ReviewerRpc(Box<mt_gpui_reviewer::HostRpcRequest>),
    /// The user clicked "Open…" inside the Presentation Reviewer toolbar.
    OpenPptxPicker,
    /// Pop the docked Presentation Reviewer out into a standalone window.
    PopOutPptxReviewer(std::path::PathBuf),
    /// Dock a standalone Presentation Reviewer window back into the main window.
    DockPptxReviewer(std::path::PathBuf),
    /// Close the docked Presentation Reviewer split pane.
    CloseDockedPptxReviewer,
}

/// Results of background orchestration operations applied to the UI store.
#[derive(Debug, Clone, PartialEq)]
pub enum OrchOutcome {
    Stop {
        result: Result<mt_core::orchestration::WorkerRecord, String>,
    },
    StopAll {
        stopped: Vec<mt_core::orchestration::WorkerRecord>,
    },
    Resume {
        worker_id: String,
        result: Result<mt_core::orchestration::WorkerRecord, String>,
    },
    Merge {
        worker_id: String,
        result: Result<mt_core::orchestration::WorktreeMergeResult, String>,
    },
    Clean {
        worker_id: String,
        force: bool,
        result: Result<mt_core::orchestration::WorkerRecord, String>,
    },
    Gate {
        result: Result<mt_core::orchestration::OrchTask, String>,
    },
    Breaker {
        parent_session_id: String,
        changed: bool,
    },
}

/// Pending bot chat open requested by the Bots view. Consumed by the render
/// loop once the Chat workspace exposes its bot-thread host API.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BotChatRequest {
    bot_id: String,
    session_id: String,
    initial_prompt: Option<String>,
}
/// Active project-level Review overlay opened from the Chat toolbar.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceReviewOverlay {
    session_id: String,
    cwd: String,
    title: String,
}
/// One installed agent CLI, shaped for the sidebar quick-start buttons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentEntry {
    pub command: String,
    pub label: String,
}

/// Pure window-title helper (the actual platform call is `Window::set_window_title`).
pub fn main_window_title(project: Option<&str>, tab: Option<&str>) -> String {
    window_title(project, tab)
}

/// Register the in-process WebView2 CDP HTTP extension (`/v1/browser/*`) once on
/// live launches, pumping incoming requests via `flume` onto the GPUI STA thread.
/// Never called in `--smoke` or `MT_HEADLESS=1` mode, and never opens a window
/// or creates `browser-profile/` until an agent explicitly opens/navigates.
fn install_browser_cdp_bridge(
    data_dir: &std::path::Path,
    theme: mt_gpui_browser::BrowserTheme,
    app_sender: flume::Sender<AppMessage>,
    cx: &mut Context<AppView>,
) {
    static BROWSER_BRIDGE_INIT: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    mt_gpui_browser::sync_theme(theme, cx);
    mt_gpui_browser::set_element_pick_handler(
        Arc::new(move |pick| {
            let _ = app_sender.send(AppMessage::BrowserElementPick(Box::new(pick)));
        }),
        cx,
    );
    if BROWSER_BRIDGE_INIT.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }

    let (browser_tx, browser_rx) = flume::unbounded::<mt_gpui_browser::GpuiBrowserTask>();
    cx.spawn(async move |_this, cx| {
        while let Ok(task) = browser_rx.recv_async().await {
            cx.update(|cx| mt_gpui_browser::execute_sta_task(task, cx));
        }
    })
    .detach();

    let screenshots_dir = data_dir.join("browser-screenshots");
    let transport = Arc::new(mt_gpui_browser::GpuiCdpTransport::new(Arc::new(
        move |task| {
            browser_tx
                .send(task)
                .map_err(|_| "Browser STA command pump is unavailable.".to_string())
        },
    )));
    let service = Arc::new(mt_gpui_browser::BrowserCdpService::new(
        transport,
        mt_gpui_browser::BrowserCdpPolicy::default(),
        screenshots_dir,
    ));
    let http_extension = Arc::new(mt_gpui_browser::BrowserHttpExtension::new(service));
    mt_core::host_spi::register_http_extension(http_extension.clone());
    // Dedicated 127.0.0.1 listener so `--agent-host` (where MT_ORCH_URL points in
    // host mode) can proxy `/v1/browser/*` back to this UI process's extension.
    static UI_BROWSER_BRIDGE_SERVER: std::sync::OnceLock<
        mt_gpui_browser::BrowserBridgeServerHandle,
    > = std::sync::OnceLock::new();
    if UI_BROWSER_BRIDGE_SERVER.get().is_none() {
        match mt_gpui_browser::start_browser_bridge_server(data_dir, http_extension) {
            Ok(handle) => {
                let _ = UI_BROWSER_BRIDGE_SERVER.set(handle);
            }
            Err(err) => eprintln!("[mt-gpui-app] failed to start UI browser bridge listener: {err}"),
        }
    }
}


/// Open the MultiTerminals GPUI window. With `smoke`, exit after the first
/// rendered frame (used with `MT_HEADLESS=1`).
pub fn run(smoke: bool) {
    // GPUI's generic element tree is extremely stack-hungry in debug builds
    // (each Button/div builder chain is a multi-dozen-KB frame). Give the UI
    // thread a generous stack so deep sidebar/chat trees never hit the Windows
    // 1 MB default during development and E2E tests.
    let result = std::thread::Builder::new()
        .name("main".to_string())
        .stack_size(32 * 1024 * 1024)
        .spawn(move || run_on_current_thread(smoke));
    match result {
        Ok(handle) => {
            if let Err(payload) = handle.join() {
                std::panic::resume_unwind(payload);
            }
        }
        Err(_) => run_on_current_thread(smoke),
    }
}

fn run_on_current_thread(smoke: bool) {
    let started = Instant::now();
    let headless = headless_requested();
    let fixture = crate::plugins::e2e_fixture_requested();
    if !smoke {
        mt_core::log::install_panic_hook();
    }
    let guard: Option<&'static mt_core::single_instance::Guard> =
        match close_flow::acquire_single_instance(
            smoke,
            headless,
            fixture,
            &mt_core::paths::user_data_dir(),
        ) {
            SingleInstanceOutcome::First(guard) => Some(Box::leak(guard)),
            SingleInstanceOutcome::ActivateExisting => return,
            SingleInstanceOutcome::Skip => None,
        };
    run_app(assets::AppAssets, move |cx| {

            // Smoke/headless launches read a private temp path and keep settings
            // in memory; normal runs load the real workspace.json and persist back.
            let workspace = if smoke || headless {
                let path = startup_workspace_path(smoke, headless, mt_core::paths::state_path());
                load_workspace(&path)
            } else {
                load_default_workspace()
            };
            let agent_host_active = mt_core::agent_host::agent_host_requested_for_launch(
                smoke,
                headless || fixture,
                workspace.state.settings.chat_agent_host,
            );
            if !smoke && !headless {
                mt_core::runtime::prune(&mt_core::paths::user_data_dir());
                crate::chat::init_backend(agent_host_active);
            }
            let startup_theme = AppTheme::from_theme(workspace.state.settings.theme);
            apply_theme(cx, startup_theme.graphite());
            cx.on_app_quit(|cx| {
                mt_gpui_browser::close(cx);
                mt_gpui_reviewer::close(cx);
                async {}
            })
            .detach();

            let platform = Arc::new(GpuiPlatform::new());
            let bridge = match TokioBridge::<AppMessage>::new() {
                Ok(bridge) => bridge,
                Err(error) => {
                    mt_core::log::log("gpui", "tokio runtime init failed", Some(&error));
                    eprintln!("mt-gpui-app: {error}");
                    cx.quit();
                    return;
                }
            };
            if let Some(guard) = guard {
                let sender = bridge.sender();
                mt_core::single_instance::watch_for_second_instance(guard, move || {
                    let _ = sender.send(AppMessage::ActivateWindow);
                });
            }

            let screens: Vec<window_state::ScreenRect> = cx
                .displays()
                .iter()
                .map(|display| {
                    let bounds = display.visible_bounds();
                    window_state::ScreenRect::new(
                        bounds.origin.x.as_f32() as f64,
                        bounds.origin.y.as_f32() as f64,
                        bounds.size.width.as_f32() as f64,
                        bounds.size.height.as_f32() as f64,
                    )
                })
                .collect();
            let placement = window_state::resolve_placement(&workspace.state.window, &screens);
            let rect = Bounds {
                origin: point(px(placement.x as f32), px(placement.y as f32)),
                size: size(px(placement.width as f32), px(placement.height as f32)),
            };
            let bounds = if placement.maximized {
                WindowBounds::Maximized(rect)
            } else {
                WindowBounds::Windowed(rect)
            };
            let window_options = titlebar_window_options(
                TitlebarWindowSpec::new("MultiTerminals")
                    .show(!headless)
                    .bounds(bounds)
                    .min_size(size(
                        px(window_state::MIN_WIDTH as f32),
                        px(window_state::MIN_HEIGHT as f32),
                    )),
            );

            let platform_for_window = platform.clone();
            open_root_window(window_options, cx, move |window, cx| {
                capture_hwnd(window, &platform_for_window);
                cx.new(|cx| {
                    AppView::new(
                        started,
                        smoke,
                        workspace,
                        platform_for_window,
                        bridge,
                        window,
                        cx,
                    )
                })
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}


/// Record the Win32 HWND of the main window for `FlashWindowEx`.
fn capture_hwnd(window: &Window, platform: &GpuiPlatform) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        // Fully qualified: `Window` also has an inherent `window_handle()`
        // returning `AnyWindowHandle`, which is not what we need here.
        if let Ok(handle) = HasWindowHandle::window_handle(window) {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                let hwnd = win32.hwnd.get();
                platform.set_hwnd(hwnd);
                win_icon::apply_window_icon(hwnd);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (window, platform);
}


/// One open terminal tab: its GPUI view plus the status/title the chrome shows.
struct TerminalTab {
    view: Entity<TerminalView>,
    _subscription: Subscription,
    _panel_subscription: Subscription,
    _agent_subscription: Subscription,
    status: TerminalStatus,
    title: Option<String>,
    cwd: Option<String>,
    started: bool,
    /// Last snapshot emitted by the terminal crate's agent tracker.
    agent: Option<AgentStatusSnapshot>,
}

/// A rectangle in window logical pixels, used for pointer hit-testing.
#[derive(Debug, Clone, Copy, PartialEq)]
struct UiRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl UiRect {
    fn from_bounds(bounds: Bounds<gpui::Pixels>) -> Self {
        Self {
            x: bounds.origin.x.as_f32(),
            y: bounds.origin.y.as_f32(),
            w: bounds.size.width.as_f32(),
            h: bounds.size.height.as_f32(),
        }
    }


    fn to_model(self) -> pane_layout::Box {
        pane_layout::Box {
            x: f64::from(self.x),
            y: f64::from(self.y),
            w: f64::from(self.w),
            h: f64::from(self.h),
        }
    }
}

/// An in-progress pointer drag (divider resize, sidebar resize or tab drag).
#[derive(Debug, Clone)]
enum DragState {
    Tab {
        session_id: String,
        start_x: f32,
        start_y: f32,
        active: bool,
    },
    Divider {
        path: String,
        area: pane_layout::Box,
        dir: PaneDir,
    },
    SidebarResize {
        start_x: f32,
        start_width: f32,
    },
    /// Dragging the left divider of the right-hand docked Presentation Reviewer panel.
    ReviewerResize {
        start_x: f32,
        start_width: f32,
    },
    /// Dragging a settings-panel or menu slider (`id` is the slider's stable id).
    Slider {
        id: String,
        rect: UiRect,
    },
}

/// Visual feedback rect for the current tab drag.
#[derive(Debug, Clone)]
struct DropHint {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: String,
}

#[derive(Debug, Clone, PartialEq)]
enum PromptPurpose {
    AddProjectPath { workspace_id: String },
    RenameProject(String),
    EditProjectPath(String),
    RenameWorkspace(String),
    NewWorkspace,
}

/// Inline text dialog (rename / edit path / add by path), backed by a real
/// `gpui_component::input::Input` (`Entity<InputState>`) for caret, selection,
/// CJK IME and standard text-editing shortcuts.
#[derive(Debug, Clone)]
struct TextPrompt {
    title: String,
    note: String,
    placeholder: String,
    initial_text: String,
    purpose: PromptPurpose,
}

#[derive(Debug, Clone)]
enum ConfirmAction {
    RemoveProject(String),
    RemoveWorkspace(String),
    SendConflictFeedback,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingConflictFeedback {
    target: mt_core::review::ReviewTarget,
    worker_id: String,
    conflicts: Vec<String>,
    target_branch: Option<String>,
}

#[derive(Debug, Clone)]
struct ConfirmDialog {
    title: String,
    note: String,
    confirm_label: String,
    action: ConfirmAction,
}

/// One-button notice dialog (old renderer's `confirmAction` with only OK).
#[derive(Debug, Clone)]
struct AlertDialog {
    title: String,
    note: String,
}

/// The terminal "Continue in a new session" dialog state.
#[derive(Debug, Clone)]
struct ContinuationModal {
    session_id: String,
    source: ContinuationSource,
    agent: String,
    mode: ContinuationMode,
}

/// One open context menu (terminal tab, project, workspace or + picker).
#[derive(Debug, Clone)]
struct ContextMenuState {
    target: ContextTarget,
    items: Vec<mt_gpui_shell::menu::MenuItem>,
    pos: (f32, f32),
    nav: MenuNav,
    chat_session_id: Option<String>,
}

/// Transient in-app toast shown above the status line for a few seconds.
#[derive(Debug, Clone)]
struct ToastMessage {
    text: String,
    error: bool,
    at: Instant,
}

#[derive(Clone)]
struct ProjectDrag {
    project_id: String,
    label: String,
}

#[derive(Clone)]
struct WorkspaceDrag {
    workspace_id: String,
    label: String,
}

/// Tiny floating label shown while dragging a sidebar row.
struct DragPreviewView {
    label: SharedString,
}

impl Render for DragPreviewView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(4.))
            .bg(gpui::rgba(0x1f2937f2))
            .text_color(gpui::white())
            .text_size(px(12.))
            .child(self.label.clone())
    }
}

/// Target of a project/workspace drag hover (computed in drag-move handlers so
/// the drop has a precise before/after index).
type PendingDrop = Option<(String, String, isize)>;

/// Quiet 24px icon-only action button: the shared [`IconButton`] primitive with
/// the view's click handler and tooltip wired in.
fn icon_button(
    theme: &GraphiteTheme,
    id: impl Into<ElementId>,
    icon: IconName,
    tooltip: impl Into<SharedString>,
    cx: &mut Context<AppView>,
    handler: impl Fn(&mut AppView, &mut Context<AppView>) + 'static,
) -> IconButton {
    let view = cx.entity().downgrade();
    IconButton::new(*theme, id, colored_icon(icon, 14., theme.fg_dim.to_hsla()))
        .size(24.)
        .tooltip(tooltip)
        .on_click(move |_: &ClickEvent, _, cx| {
            if let Some(view) = view.upgrade() {
                view.update(cx, |this, cx| handler(this, cx));
            }
        })
}

/// The window's root view.
pub struct AppView {
    started: Instant,
    smoke: bool,
    frames_rendered: u64,
    first_frame_logged: bool,
    workspace: LoadedWorkspace,
    persistence: SettingsPersistence,
    groups: Vec<SidebarGroup>,
    selected_project: Option<String>,
    active_tab: MainTab,
    menu_open: bool,
    settings: SettingsState,
    /// Opt-in background chat keepalive selected for this launch.
    agent_host_active: bool,
    status: String,
    terminals: HashMap<String, TerminalTab>,
    layout: Option<PaneLayout>,
    active_session: Option<String>,
    pty_client: Arc<PtyClient>,
    pending_terminal_focus: bool,
    pending_terminal_follow: Option<String>,
    conversation_sweep_running: bool,
    platform: Arc<GpuiPlatform>,
    bridge: TokioBridge<AppMessage>,
    chat: Entity<ChatWorkspace>,
    _chat_subscription: Subscription,
    plugins: plugin_surface::PluginSurfaces,
    fixture_dir: Option<PathBuf>,
    workflows_fixture_dir: Option<PathBuf>,
    live_plugins: bool,
    // Shell parity runtime state.
    attention: AttentionTracker,
    window_focused: bool,
    _activation_subscription: Subscription,
    _visibility_subscription: Subscription,
    update_phase: UpdatePhase,
    update_dialog_open: bool,
    update_tx: Option<flume::Sender<UpdateCommand>>,
    pending_window_activation: bool,
    current_title: String,
    git_meta: GitMetaCache,
    agents: Option<Vec<AgentEntry>>,
    pane_area: Rc<RefCell<Option<UiRect>>>,
    chip_rects: Rc<RefCell<HashMap<String, UiRect>>>,
    drag: Option<DragState>,
    drop_hint: Option<DropHint>,
    close_prompt: Option<ClosePrompt>,
    close_controller: CloseController,
    text_prompt: Option<TextPrompt>,
    text_prompt_input: Entity<InputState>,
    _text_prompt_subscription: Subscription,
    pending_text_prompt_init: bool,
    confirm_dialog: Option<ConfirmDialog>,
    pending_conflict_feedback: Option<PendingConflictFeedback>,
    /// In-flight background orchestration actions (keys such as
    /// `stop:<worker_id>`); duplicate clicks are ignored while present.
    orch_pending_actions: events::PendingActionSet,
    _bounds_subscription: Subscription,
    pending_pick_workspace: Option<String>,
    pending_project_drop: PendingDrop,
    pending_workspace_drop: PendingDrop,
    e2e_command_sent: bool,
    // Settings/menu/context-menu parity state.
    shells: Vec<ShellEntry>,
    openers: Vec<OpenerEntry>,
    menu_nav: MenuNav,
    context_menu: Option<ContextMenuState>,
    last_pointer: (f32, f32),
    slider_rects: Rc<RefCell<HashMap<String, UiRect>>>,
    pending_quote: Option<String>,
    pending_chat_drop: Vec<String>,
    pending_browser_pick: Option<mt_gpui_browser::BrowserElementPick>,
    pending_reviewer_rpcs: Vec<mt_gpui_reviewer::HostRpcRequest>,
    reviewer_sending: bool,
    docked_reviewer: Option<Entity<mt_gpui_reviewer::ReviewerView>>,
    docked_reviewer_width: f32,
    pending_docked_reviewer_open: Option<std::path::PathBuf>,
    pending_orch_prompts: Vec<(String, String)>,
    alert_dialog: Option<AlertDialog>,
    continuation: Option<ContinuationModal>,
    pending_bot_chat: Option<BotChatRequest>,
    pending_bot_wakes: Vec<(String, String)>,
    last_bot_bindings: HashMap<String, (Option<String>, String, Option<bool>)>,
    last_chat_meta: Vec<(String, String, Option<bool>, Option<String>)>,
    /// Bot thread ids currently reporting a working turn (for Done notices).
    bot_thread_working: HashSet<String>,
    state_warning: Option<String>,
    save_error_active: bool,
    toast: Option<ToastMessage>,
    pending_exit_request: bool,
    orch: Entity<OrchestrationUi>,
    _orch_subscription: Subscription,
    review: Entity<ReviewView>,
    _review_subscription: Subscription,
    review_request_gen: u64,
    workspace_review: Option<WorkspaceReviewOverlay>,
    chat_drain_scheduled: bool,
    worker_chat_mounted: bool,
    /// Chat session ids currently hydrated into `self.chat` (lazy restore keeps
    /// unvisited historical chats deferred in `workspace.state.sessions`).
    hydrated_chat_ids: HashSet<String>,
    /// The initial blank chat session created by `ChatWorkspace::new`; filtered
    /// out of `workspace.json` while it remains untouched.
    chat_placeholder_id: Option<String>,
    /// Most recently focused non-bot chat session id (persisted as
    /// `activeSessionId` when closing from the Chat surface).
    active_chat_session: Option<String>,
    /// Deferred chat session id queued for on-demand hydration on next render.
    pending_chat_open: Option<String>,
    /// Cached file-capable openers for terminal link panels (never queried synchronously).
    file_openers: Vec<LinkOpenEditor>,
    /// Agent status trackers for terminal sessions that have no mounted `TerminalView`.
    background_agent_trackers: HashMap<String, mt_gpui_terminal::agent_state::AgentStatusTracker>,
    /// Daemon-published/OSC cleaned titles for terminal sessions (including unopened tabs).
    live_titles: HashMap<String, String>,
    /// Generation counter for 400ms debounced workspace.json saves.
    save_debounce_gen: u64,
    /// Timestamp of the toast whose 4-second expiry timer is already scheduled.
    toast_timer_at: Option<Instant>,
    /// Guard so `UpdatePhase::Installing` only schedules one auto-exit timer.
    update_exit_scheduled: bool,
}


impl AppView {
    fn new(
        started: Instant,
        smoke: bool,
        workspace: LoadedWorkspace,
        platform: Arc<GpuiPlatform>,
        bridge: TokioBridge<AppMessage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let headless = headless_requested();
        let fixture = crate::plugins::e2e_fixture_requested();
        let settings = SettingsState::from_settings(&workspace.state.settings);
        let graphite = *settings.theme.graphite();
        let persistence = SettingsPersistence::for_launch(smoke, headless, workspace.path.clone());

        let mut workspace = workspace;
        let initial_chat_session = workspace
            .state
            .active_session_id
            .clone()
            .and_then(|id| {
                workspace
                    .state
                    .sessions
                    .iter()
                    .find(|s| s.id == id && s.surface.as_deref() == Some("chat"))
                    .cloned()
            });
        let initial_chat_active = initial_chat_session.as_ref().map(|s| s.id.clone());
        let initial_chat_project = initial_chat_session.as_ref().map(|s| s.project_id.clone());
        let startup = project_layouts::startup_layout(&mut workspace.state);
        let layout = startup.layout.clone();
        let active_session = startup.focus.clone();
        let open_session_ids = startup.sessions_to_open.clone();
        let groups = sidebar_groups(&workspace.state);
        let selected_project = initial_chat_project
            .filter(|pid| workspace.state.projects.iter().any(|p| p.id == *pid))
            .or_else(|| workspace.state.active_project_id.clone());
        let chat_cwd = resolve_terminal_cwd(
            &groups,
            selected_project.as_deref(),
            &mt_core::paths::home_dir(),
        );
        let chat_project = selected_project_name(&groups, selected_project.as_deref());
        let chat_runtime = bridge.handle().ok();
        let requested_host = mt_core::agent_host::agent_host_requested_for_launch(
            smoke,
            headless || fixture,
            settings.chat_agent_host,
        );
        let mode = plugin_mode(smoke, headless);
        // Resolve host availability ONCE via `init_backend` before creating
        // `ChatWorkspace`. Its return value is the single effective decision:
        // it matches `host_spi` hooks, orchestration backend, `set_launch_active`
        // and `AppView.agent_host_active`, and is what `ChatBackendRouter` uses.
        let agent_host_active = crate::chat::resolve_effective_host(
            requested_host,
            mode == PluginMode::Live,
            crate::chat::init_backend,
        );
        let chat = cx.new(|cx| {
            ChatWorkspace::new(
                window,
                cx,
                smoke,
                chat_runtime,
                chat_cwd,
                chat_project,
                agent_host_active,
            )
        });
        chat.update(cx, |chat, cx| chat.set_theme(graphite, cx));
        chat.update(cx, |chat, cx| {
            chat.set_chat_width(settings.chat_width.map(|w| w as f32), cx);
            let zoom = mt_gpui_shell::shell_settings::chat_zoom_scale(settings.font_size);
            chat.set_font_zoom(zoom, cx);
            chat.set_pptx_reviewer_enabled(settings.plugins.pptx_reviewer, cx);
        });
        if e2e_flag("MT_GPUI_E2E_CHAT_DEMO") {
            let open_sheet = e2e_flag("MT_GPUI_E2E_CHAT_SHEET");
            chat.update(cx, |chat, cx| chat.seed_e2e_demo(open_sheet, cx));
        }
        // Plugins emit `plugin:event` through the host SPI; wire that onto the
        // shell broadcast channel before any live service can emit.
        host_events::install_plugin_event_emitter();
        let plugin_data_dir = mt_core::paths::user_data_dir();
        let plugin_backends = build_plugin_backends(mode, &plugin_data_dir, &workspace.state.settings.plugins);
        if mode == PluginMode::Live {
            install_browser_cdp_bridge(
                &plugin_data_dir,
                settings.theme.browser_theme(),
                bridge.sender(),
                cx,
            );
            pptx_reviewer::install_reviewer_handlers(
                bridge.sender(),
                settings.theme.reviewer_theme(),
                cx,
            );
        }
        let status = match &workspace.problem {
            Some(problem) => format!("workspace.json unreadable ({problem}); showing defaults"),
            None => {
                let count = workspace.state.projects.len();
                if count == 0 {
                    "No projects yet".to_string()
                } else {
                    format!("Loaded {count} project(s)")
                }
            }
        };

        let _chat_subscription = cx.subscribe(
            &chat,
            |this, _chat, event: &ChatWorkspaceEvent, cx| {
                this.handle_chat_event(event, cx);
            },
        );
        let orch = cx.new(OrchestrationUi::new);
        orch.update(cx, |ui, cx| ui.request_refresh(cx));
        let _orch_subscription = cx.subscribe(
            &orch,
            |this, _ui, event: &OrchestrationUiEvent, cx| {
                this.handle_orch_event(event, cx);
            },
        );
        let review = cx.new(|cx| {
            ReviewView::new(
                graphite,
                mt_core::review::ReviewTarget::Worker { worker_id: String::new() },
                window,
                cx,
            )
        });
        let _review_subscription = cx.subscribe(
            &review,
            |this, _view, event: &ReviewViewEvent, cx| {
                this.handle_review_event(event, cx);
            },
        );

        let (pty_tx, pty_rx) = flume::unbounded::<PtyEvent>();
        let sink: mt_core::pty_client::Sink = Arc::new(move |event| {
            let _ = pty_tx.send(event);
        });
        let pty_client = Arc::new(PtyClient::new(mt_core::paths::user_data_dir(), sink));

        // PTY output arrives on the daemon reader thread; this entity task
        // receives it on the GPUI foreground thread, feeds the terminal view and
        // then acks the daemon so the credit window stays open.
        cx.spawn(async move |this, cx| {
            while let Ok(event) = pty_rx.recv_async().await {
                let alive = this
                    .update(cx, |view, cx| view.handle_pty_event(event, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();

        // Async wake pump: background tasks send `AppMessage`; this entity task
        // receives it and updates the view on the UI thread, so GPUI repaints.
        let pump = bridge.pump_handle();
        cx.spawn(async move |this, cx| {
            while let Ok(message) = pump.recv().await {
                let alive = this
                    .update(cx, |view, cx| view.handle_message(message, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();

        if smoke {
            // Wait for the first rendered frame (plus a short settle) and quit.
            cx.spawn(async move |this, cx| {
                let smoke_started = Instant::now();
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(40))
                        .await;
                    let snapshot = this
                        .update(cx, |view, _| {
                            (view.frames_rendered, view.started.elapsed().as_millis())
                        })
                        .ok();
                    let Some((frames, elapsed_ms)) = snapshot else {
                        break;
                    };
                    if frames > 0 && smoke_started.elapsed() >= Duration::from_millis(250) {
                        println!(
                            "[smoke] first frame rendered at {} ms (frames={frames}, elapsed={elapsed_ms} ms); quitting",
                            elapsed_ms
                        );
                        cx.update(|cx| cx.quit());
                        break;
                    }
                    if smoke_started.elapsed() > Duration::from_secs(15) {
                        println!("[smoke] timed out waiting for first frame (frames={frames})");
                        cx.update(|cx| cx.quit());
                        break;
                    }
                }
            })
            .detach();
        }

        let text_prompt_input = cx.new(|cx| new_input_state(window, cx, ""));
        let text_prompt_subscription = cx.subscribe(
            &text_prompt_input,
            |this, _state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) && this.text_prompt.is_some() {
                    this.submit_text_prompt(cx);
                }
            },
        );
        let window_focused = window.is_window_active();
        let activation_subscription = cx.observe_window_activation(window, |this, window, cx| {
            this.window_focused = window.is_window_active();
            if this.window_focused {
                this.clear_active_attention(cx);
                let active = this.selected_project.clone();
                if let Some(project_id) = active {
                    this.refresh_git_meta(project_id);
                }
            } else {
                // Losing focus dismisses popups, matching menu.ts blur listener.
                this.menu_open = false;
                this.context_menu = None;
            }
            this.cancel_drag();
            this.sync_terminal_focus(cx);
            cx.notify();
        });
        let bounds_subscription = cx.observe_window_bounds(window, |this, window, cx| {
            this.capture_window_bounds(window);
            cx.notify();
        });
        let visibility_subscription = cx.observe_window_visibility(window, |this, visibility, _window, cx| {
            this.sync_docked_reviewer_visibility(false, visibility.is_visible(), cx);
        });
        {
            let weak = cx.weak_entity();
            window.on_window_should_close(cx, move |window, cx| match weak.upgrade() {
                Some(view) => view.update(cx, |view, cx| view.on_should_close(window, cx)),
                None => true,
            });
        }

        // Update worker: owns UpdateController<CoreUpdateBackend> and never
        // blocks the UI thread. In smoke/headless mode no command is ever sent.
        let (update_tx, update_rx) = flume::unbounded::<UpdateCommand>();
        if let Ok(handle) = bridge.handle() {
            let out = bridge.sender();
            handle.spawn_blocking(move || {
                let mut controller = UpdateController::core();
                while let Ok(command) = update_rx.recv() {
                    let phase = updates::run_update_command(&mut controller, &command);
                    let installing = matches!(phase, UpdatePhase::Installing { .. });
                    if out.send(AppMessage::UpdatePhase(phase)).is_err() || installing {
                        break;
                    }
                }
            });
        }

        // Host event channel: `GpuiShellBridge::emit` (chat/mod.rs) forwards into
        // `crate::host_events::emit`; this task turns each event into a UI message.
        if let Ok(handle) = bridge.handle() {
            let sender = bridge.sender();
            handle.spawn(async move {
                let mut rx = host_events::subscribe();
                while let Ok(event) = rx.recv().await {
                    if let Some(update) = crate::orchestration_ui::parse_host_event(&event) {
                        if sender.send(AppMessage::OrchUpdate(update)).is_err() {
                            break;
                        }
                    }
                    let notice = host_events::classify(&event);
                    if sender.send(AppMessage::HostNotice(notice)).is_err() {
                        break;
                    }
                }
            });
        }

        let state_warning = workspace
            .problem
            .as_ref()
            .map(|problem| format!("workspace.json unreadable ({problem}); showing defaults"));

        let mut view = Self {
            started,
            smoke,
            frames_rendered: 0,
            first_frame_logged: false,
            workspace,
            persistence,
            groups,
            selected_project,
            // Smoke starts on Workflows so the embedded plugin entity is actually
            // painted before exit; normal launches keep Terminal as the default tab.
            // The E2E screenshot hook (`MT_GPUI_E2E_TAB`) overrides the start tab
            // and optionally opens the settings menu; production launches leave it unset.
            active_tab: if smoke {
                MainTab::Workflows
            } else if let Some(e2e_tab) = e2e_start_tab() {
                e2e_tab
            } else if initial_chat_active.is_some() {
                MainTab::Chat
            } else {
                MainTab::Terminal
            },
            menu_open: e2e_gear_menu_open(),
            settings,
            agent_host_active,
            status,
            terminals: HashMap::new(),
            layout,
            active_session,
            pty_client,
            pending_terminal_focus: true,
            pending_terminal_follow: None,
            conversation_sweep_running: false,
            platform,
            bridge,
            chat,
            _chat_subscription,
            plugins: plugin_surface::PluginSurfaces::default(),
            fixture_dir: None,
            workflows_fixture_dir: None,
            live_plugins: mode == PluginMode::Live,
            attention: AttentionTracker::new(),
            window_focused,
            _activation_subscription: activation_subscription,
            _visibility_subscription: visibility_subscription,
            update_phase: UpdatePhase::Idle,
            update_dialog_open: false,
            update_tx: Some(update_tx),
            pending_window_activation: false,
            current_title: String::new(),
            git_meta: GitMetaCache::new(),
            agents: None,
            pane_area: Rc::new(RefCell::new(None)),
            chip_rects: Rc::new(RefCell::new(HashMap::new())),
            drag: None,
            drop_hint: None,
            close_prompt: None,
            close_controller: CloseController::new(),
            text_prompt: None,
            text_prompt_input,
            _text_prompt_subscription: text_prompt_subscription,
            pending_text_prompt_init: false,
            confirm_dialog: None,
            pending_conflict_feedback: None,
            orch_pending_actions: events::PendingActionSet::default(),
            _bounds_subscription: bounds_subscription,
            pending_pick_workspace: None,
            pending_project_drop: None,
            pending_workspace_drop: None,
            e2e_command_sent: false,
            shells: Vec::new(),
            openers: Vec::new(),
            menu_nav: MenuNav::default(),
            context_menu: None,
            last_pointer: (0.0, 0.0),
            slider_rects: Rc::new(RefCell::new(HashMap::new())),
            pending_quote: None,
            pending_chat_drop: Vec::new(),
            pending_browser_pick: None,
            pending_reviewer_rpcs: Vec::new(),
            reviewer_sending: false,
            docked_reviewer: None,
            docked_reviewer_width: pptx_reviewer::DEFAULT_DOCKED_REVIEWER_WIDTH,
            pending_docked_reviewer_open: None,
            pending_orch_prompts: Vec::new(),
            alert_dialog: None,
            continuation: None,
            pending_bot_chat: None,
            pending_bot_wakes: Vec::new(),
            last_bot_bindings: HashMap::new(),
            last_chat_meta: Vec::new(),
            bot_thread_working: HashSet::new(),
            state_warning,
            save_error_active: false,
            toast: None,
            pending_exit_request: false,
            orch,
            _orch_subscription,
            review,
            _review_subscription,
            review_request_gen: 0,
            workspace_review: None,
            chat_drain_scheduled: false,
            worker_chat_mounted: false,
            hydrated_chat_ids: HashSet::new(),
            chat_placeholder_id: None,
            active_chat_session: initial_chat_active.clone(),
            pending_chat_open: None,
            file_openers: Vec::new(),
            background_agent_trackers: HashMap::new(),
            live_titles: HashMap::new(),
            save_debounce_gen: 0,
            toast_timer_at: None,
            update_exit_scheduled: false,
        };
        view.mount_initial_plugins(plugin_backends, window, cx);
        view.chat_placeholder_id = view.chat.read(cx).active_tab_id();
        view.drop_leaked_chat_placeholder();
        view.capture_window_bounds(window);
        view.apply_window_title(window);
        view.restore_chat_workspace(window, initial_chat_active.as_deref(), cx);
        view.open_restored_sessions(&open_session_ids, cx);
        view.ensure_e2e_terminal(cx);
        view.refresh_all_git();
        view.load_agents();
        view.sync_bots_projects(cx);
        view.load_shells_and_openers();
        view.configure_bots_host(cx);
        view.sync_bot_workers(cx);
        if crate::plugins::e2e_fixture_requested() {
            if let Some((tab_id, worker_id, session_id, cwd)) = e2e_headless_worker_request() {
                let launch = mt_core::orchestration::WorkerLaunch {
                    worker_id: worker_id.clone(),
                    parent_session_id: "sess_alpha".into(),
                    tab_id,
                    session_id: session_id.clone(),
                    agent: "pi".into(),
                    cwd,
                    provider: None,
                    model: None,
                    effort: None,
                    permission: "default".into(),
                    resume: false,
                };
                let ctx = mt_core::orchestration::LaunchContext::worker(&session_id, &worker_id);
                if let Err(error) = mt_core::orchestration::build_worker_spec(&launch)
                    .and_then(|spec| mt_core::chat_process::open_headless_validated(spec, ctx))
                {
                    mt_core::log::log("gpui", "e2e headless worker failed", Some(&error));
                }
            }
            if let Some((bot_id, session_id)) = e2e_open_bot_thread_request() {
                cx.spawn(async move |this, cx| {
                    for _ in 0..30 {
                        cx.background_executor()
                            .timer(Duration::from_millis(200))
                            .await;
                        let opened = this.update(cx, |view, cx| {
                            let ready = view
                                .plugins
                                .bots
                                .read(cx, |bots| bots.thread_context(&bot_id, &session_id).is_some())
                                .unwrap_or(false);
                            if !ready {
                                return false;
                            }
                            view.pending_bot_chat = Some(BotChatRequest {
                                bot_id: bot_id.clone(),
                                session_id: session_id.clone(),
                                initial_prompt: None,
                            });
                            view.select_tab(MainTab::Bots, cx);
                            cx.notify();
                            true
                        });
                        match opened {
                            Ok(true) | Err(_) => break,
                            Ok(false) => {}
                        }
                    }
                })
                .detach();
            }
        }
        if !smoke && e2e_flag("MT_GPUI_E2E_VISUAL") {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1600))
                    .await;
                let _ = this.update(cx, |_view, cx| {
                    let theme = VisualTheme::Dark;
                    let request = VisualPreviewRequest::inline(
                        e2e_visual_html(),
                        "Latency by region",
                    )
                    .with_theme(theme);
                    mt_gpui_visual::open_or_update(cx, request, theme);
                });
            })
            .detach();
        }
        if !smoke {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_secs(3))
                        .await;
                    if this
                        .update(cx, |view, cx| view.request_conversation_sweep(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        view
    }


    fn active_terminal(&self) -> Option<&TerminalTab> {
        self.active_session
            .as_deref()
            .and_then(|id| self.terminals.get(id))
    }

    fn active_terminal_title(&self) -> Option<String> {
        self.active_terminal().and_then(|tab| tab.title.clone())
    }

    fn apply_window_title(&mut self, window: &mut Window) {
        let project = selected_project_name(&self.groups, self.selected_project.as_deref());
        let tab = match self.active_tab {
            MainTab::Terminal => self
                .active_terminal_title()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| "Terminal".to_string()),
            other => other.label().to_string(),
        };
        let title = main_window_title(project.as_deref(), Some(tab.as_str()));
        if title != self.current_title {
            window.set_window_title(&title);
            self.current_title = title;
        }
    }

    /// Borrow the single-source-of-truth project session registry over shell
    /// state and hydrated chat slots.
    fn session_registry<'a>(
        &'a self,
        chat_slots: &'a [(String, String)],
        active_chat: Option<&'a str>,
        chat_surface_visible: bool,
    ) -> session_registry::SessionRegistry<'a> {
        session_registry::SessionRegistry {
            sessions: &self.workspace.state.sessions,
            chat_slots,
            selected_project: self.selected_project.as_deref(),
            active_chat,
            active_session: self.active_session.as_deref(),
            chat_placeholder_id: self.chat_placeholder_id.as_deref(),
            layout: self.layout.as_ref(),
            chat_surface_visible,
        }
    }
    /// Describe the live agent terminal a chat face can follow, if any.
    fn terminal_follow_target(
        &self,
        session_id: &str,
    ) -> Option<(AgentKind, String, Option<String>, String)> {
        let tab = self.terminals.get(session_id)?;
        if !tab.started
            || matches!(
                tab.status,
                TerminalStatus::Failed(_) | TerminalStatus::Exited { .. } | TerminalStatus::DryRun(_)
            )
        {
            return None;
        }
        let session = self.workspace.state.sessions.iter().find(|session| {
            session.id == session_id && session.surface.as_deref() != Some("chat")
        })?;
        let command = session.command.as_deref()?.trim();
        let agent = AgentKind::from_command(command)?;
        let cwd = tab
            .cwd
            .clone()
            .filter(|cwd| !cwd.trim().is_empty())
            .unwrap_or_else(|| session.cwd.clone());
        Some((
            agent,
            cwd,
            session.conversation_id.clone(),
            tab.title.clone().unwrap_or_else(|| session.title.clone()),
        ))
    }

    /// Open the ephemeral terminal-follow chat face queued by select_tab.
    fn enter_pending_terminal_follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session_id) = self.pending_terminal_follow.take() else {
            return;
        };
        if self.active_tab != MainTab::Chat {
            return;
        }
        let Some((agent, cwd, conversation_id, title)) = self.terminal_follow_target(&session_id)
        else {
            return;
        };
        let opened = self.chat.update(cx, |chat, cx| {
            chat.open_terminal_follow(
                window,
                cx,
                &session_id,
                agent,
                &cwd,
                conversation_id.as_deref(),
                Some(&title),
            )
        });
        if opened {
            self.clear_active_attention(cx);
            self.status = format!("Following terminal: {title}");
            self.request_conversation_sweep(cx);
        }
    }

    /// Ask a background thread which conversation each live agent terminal owns
    /// (old renderer rememberConversations, run on the UI tick).
    fn request_conversation_sweep(&mut self, _cx: &mut Context<Self>) {
        if self.smoke || self.conversation_sweep_running {
            return;
        }
        let tabs: Vec<(String, String, String)> = self
            .workspace
            .state
            .sessions
            .iter()
            .filter(|session| session.surface.as_deref() != Some("chat"))
            .filter_map(|session| {
                let command = session.command.as_deref()?.trim();
                AgentKind::from_command(command)?;
                Some((session.id.clone(), command.to_string(), session.cwd.clone()))
            })
            .collect();
        if tabs.is_empty() {
            return;
        }
        let Ok(handle) = self.bridge.handle() else {
            return;
        };
        let pty = self.pty_client.clone();
        let sender = self.bridge.sender();
        let home = mt_core::paths::home_dir();
        self.conversation_sweep_running = true;
        drop(handle.spawn_blocking(move || {
            let sessions = pty.list();
            let answers = mt_core::agent_session::sweep_terminal_conversations(&home, &tabs, &sessions);
            let _ = sender.send(AppMessage::AgentConversations(answers));
        }));
    }


    /// Accessors kept for scripted shell probes and tests.
    pub fn take_pending_quote(&mut self) -> Option<String> {
        self.pending_quote.take()
    }

    pub fn take_pending_chat_drop(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_chat_drop)
    }



}


impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.chat_drain_scheduled {
            self.chat_drain_scheduled = true;
            cx.defer_in(window, |this, window, cx| {
                this.chat_drain_scheduled = false;
                this.drain_chat_requests(window, cx);
            });
        }
        if self.pending_text_prompt_init {
            self.pending_text_prompt_init = false;
            if let Some(prompt) = self.text_prompt.clone() {
                let input = self.text_prompt_input.clone();
                cx.defer_in(window, move |_this, window, cx| {
                    input.update(cx, |state, cx| {
                        state.set_placeholder(prompt.placeholder.clone(), window, cx);
                        state.set_value(prompt.initial_text.clone(), window, cx);
                        state.focus(window, cx);
                    });
                });
            }
        }
        self.frames_rendered += 1;
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            println!(
                "{}[frame] first render at {} ms (projects={}, groups={}, smoke={})",
                if self.smoke { "[smoke] " } else { "" },
                self.started.elapsed().as_millis(),
                self.workspace.state.projects.len(),
                self.groups.len(),
                self.smoke,
            );
        }

        if let Some(chat_id) = self.pending_chat_open.take() {
            let _ = self.hydrate_chat_session(&chat_id, window, cx);
        }
        if let Some(toast) = &self.toast {
            let target_at = toast.at;
            let remaining = Duration::from_secs(4).saturating_sub(target_at.elapsed());
            if remaining.is_zero() {
                self.toast = None;
                self.toast_timer_at = None;
            } else if self.toast_timer_at != Some(target_at) {
                self.toast_timer_at = Some(target_at);
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(remaining).await;
                    let _ = this.update(cx, |view, cx| {
                        if view.toast.as_ref().is_some_and(|t| t.at == target_at) {
                            view.toast = None;
                            view.toast_timer_at = None;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        if self.pending_window_activation {
            self.pending_window_activation = false;
            window.activate_window();
        }
        if self.pending_exit_request {
            self.pending_exit_request = false;
            cx.defer_in(window, |this, window, cx| {
                this.request_exit(window, cx);
            });
        }
        if !self.settings.plugin_tab_visible(self.active_tab) {
            self.active_tab = MainTab::Terminal; self.clear_orch_overlay(cx);
            self.pending_terminal_focus = true;
        }
        self.apply_window_title(window);

        if self.pending_terminal_focus && self.active_tab == MainTab::Terminal {
            let view = self.active_terminal().map(|tab| tab.view.clone());
            self.pending_terminal_focus = false;
            if let Some(view) = view {
                cx.defer_in(window, move |_this, window, cx| {
                    window.focus(&view.focus_handle(cx), cx);
                });
            }
        }

        let theme = self.settings.theme.graphite();
        let viewport_w = window.viewport_size().width.as_f32();
        self.sync_docked_reviewer_visibility(false, window.is_visible(), cx);
        let docked_reviewer_w = self.active_docked_reviewer_width(viewport_w);
        let mut body = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_row()
            .overflow_hidden();
        if self.settings.sidebar_visible {
            body = body.child(self.render_sidebar(theme, cx));
        }
        body = body.child(self.render_main(window, theme, cx));
        if let Some(docked) = self.render_docked_reviewer(viewport_w, theme, cx) {
            body = body.child(docked);
        }

        let mut root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.canvas.to_hsla())
            .text_color(theme.fg.to_hsla())
            .text_size(px(theme.type_scale.base_lg))
            .capture_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_move(cx.listener(Self::handle_root_mouse_move))
            .capture_any_mouse_up(cx.listener(Self::handle_root_mouse_up))
            .on_drop::<ExternalPaths>(cx.listener(
                |this, paths: &ExternalPaths, _window, cx| {
                    this.handle_external_drop(paths, cx);
                },
            ))
            .child(self.render_title_bar(cx));
        if let Some(warning) = self.state_warning.clone() {
            root = root.child(
                h_stack(8.)
                    .id("state-warning")
                    .justify_between().px(px(10.)).py(px(4.)).flex_none()
                    .bg(theme.surface.to_hsla()).border_b_1().border_color(theme.danger.to_hsla())
                    .text_size(px(theme.type_scale.small)).text_color(theme.danger.to_hsla())
                    .child(div().flex_1().min_w_0().child(warning))
                    .child(
                        Button::new(*theme, "state-warning-dismiss", "Dismiss")
                            .ghost().sm()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.state_warning = None;
                                cx.notify();
                            })),
                    ),
            );
        }
        root = root.child(body);
        if self.menu_open {
            root = root.child(self.render_menu_overlay(window, theme, cx));
        }
        if self.context_menu.is_some() {
            root = root.child(self.render_context_menu(window, theme, cx));
        }
        if let Some(toast) = self.toast.clone() {
            if toast.at.elapsed() < Duration::from_secs(4) {
                let toast_right = 18.0 + docked_reviewer_w.unwrap_or(0.0);
                root = root.child(
                    div()
                        .id("app-toast")
                        .absolute().bottom(px(18.)).right(px(toast_right)).px(px(12.)).py(px(6.))
                        .rounded(px(theme.metrics.radius)).bg(theme.surface.to_hsla()).border_1()
                        .border_color(if toast.error { theme.danger.to_hsla() } else { theme.rule.to_hsla() })
                        .text_color(if toast.error { theme.danger.to_hsla() } else { theme.fg.to_hsla() })
                        .text_size(px(theme.type_scale.small)).occlude()
                        .child(toast.text),
                );
            }
        }
        if self.update_dialog_open {
            if let Some(prompt) = updates::prompt_for(&self.update_phase) {
                root = root.child(self.render_update_modal(theme, &prompt, cx));
            }
        }
        if let Some(prompt) = self.close_prompt.clone() {
            root = root.child(self.render_close_modal(theme, &prompt, cx));
        }
        if let Some(prompt) = self.text_prompt.clone() {
            root = root.child(self.render_text_prompt_modal(theme, &prompt, cx));
        }
        if let Some(dialog) = self.confirm_dialog.clone() {
            root = root.child(self.render_confirm_modal(theme, &dialog, cx));
        }
        if let Some(alert) = self.alert_dialog.clone() {
            root = root.child(self.render_alert_modal(theme, &alert, cx));
        }
        if let Some(modal) = self.continuation.clone() {
            root = root.child(self.render_continuation_modal(theme, &modal, cx));
        }
        root
    }
}

impl Drop for AppView {
    fn drop(&mut self) {
        // Detach from the daemon without ending its terminals: closing the
        // window must leave running shells alive.
        self.pty_client.disconnect();
        // Chat agent processes belong to the window that showed them.
        if !self.smoke {
            if self.agent_host_active {
                mt_core::orchestration::disconnect_remote();
            } else {
                mt_core::orchestration::shutdown();
                mt_core::chat_process::shutdown_all();
            }
        }
        if self.live_plugins {
            mt_plugin_workflows::shutdown();
            mt_plugin_bots::shutdown();
        }
        // Smoke/headless fixture backends live in a private temp dir.
        if let Some(dir) = &self.fixture_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
        if let Some(dir) = &self.workflows_fixture_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod headless_e2e_tests;

