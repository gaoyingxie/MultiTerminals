//! MultiTerminals' GPUI application shell.
//!
//! The crate is split so the non-UI seams stay unit-testable without a GPUI
//! window:
//!
//! - [`workspace`] — reads the real `workspace.json` through `mt-core` and turns
//!   it into sidebar groups using `mt-workspace-model`'s pure functions.
//! - [`settings`] — the settings model mapped to/from `mt_core::types::Settings`.
//! - [`persist`] — path-injected settings persistence and smoke/headless isolation.
//! - [`notify`] — notification runtime wiring (attention tracker, delivery sink,
//!   Windows toast + click activation).
//! - [`updates`] — update-check integration over `mt_gpui_shell::update`.
//! - [`actions`] — key/menu wiring over `mt_gpui_shell::shortcuts` and `menu`.
//! - [`bridge`] — tokio runtime + flume command channel + async wake pump for
//!   GPUI, so background work never touches the UI thread directly.
//! - [`platform`] — `mt_core::platform::PlatformOps` implementation for the GPUI
//!   shell (rfd / open / arboard / Win32 FlashWindowEx).
//! - [`sound`] — embedded WAV notification sounds played with Win32 PlaySoundW.
//! - [`app`] — the GPUI window: custom title bar, sidebar, tabs and settings.

pub mod actions;
pub mod app;
pub mod close_flow;
pub mod context_menu;
pub mod drop_paths;
pub mod git_meta;
pub mod host_events;
pub mod orchestration_ui;
pub mod menu_ui;
pub mod project_layouts;
pub mod terminal_agent;
pub mod window_state;
pub mod chat;
pub mod bridge;
pub mod notify;
pub mod persist;
pub mod platform;
pub mod plugins;
pub mod review;
pub mod settings;
pub mod sound;
pub mod terminal;
pub mod updates;
pub mod workspace;

/// Re-exported so the thin root binary can reach `mt_core::agent_host::run_from_args`
/// without adding a second root dependency.
pub use mt_core;
/// Re-exported for the root binary's `--agent-host` branch to register the browser bridge proxy.
pub use mt_gpui_browser::host_proxy::install_browser_host_proxy;
