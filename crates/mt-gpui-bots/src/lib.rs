//! GPUI Bots plugin: sidebar, 0.9.9 36px workspace top bar (`Chat | Items |
//! Automations | Profile`), toggleable right Activity sidebar,
//! and modals.
//!
//! The crate is deliberately split so the non-UI logic stays unit-testable
//! without a GPU or a window:
//!
//! - [`model`] — pure ported helpers (items, schedules, triggers, MCP/skills,
//!   observability formatting, avatars, profile draft diffing).
//! - [`state`] — headless view state and action builders.
//! - [`actions`] — action enum + execution against `BotsService`.
//! - [`bridge`] — tokio runtime + flume wake channel for background work.
//! - [`view`] — the GPUI entity rendering the plugin.
//! - [`headless`] — fixture helpers used by the smoke binary and tests.

pub mod actions;
pub mod backend;
pub mod bridge;
pub mod events;
pub mod forms;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod headless;
#[cfg(test)]
mod tests_parity;
#[cfg(test)]
mod tests_oracle;
#[cfg(test)]
mod tests_automation_form;
#[cfg(test)]
mod tests_navigation;
mod chrome;
mod panels;
mod thread_tab;
mod right_panel;
mod navigation;
mod workspace_bar;
pub mod model;
pub mod projection;
pub mod state;
pub mod view;

// gpui-kit is the window/application bootstrap dependency used by the host;
// referencing it here keeps the manifest contract explicit.
use gpui_kit as _;
pub use actions::{execute_action, ActionData, ActionOutcome, BotsAction};
pub use backend::SilentAutomationRunner;
pub use events::{
    BotChatPersona, BotThreadContext, BotThreadNotice, BotThreadNoticeKind, BotsEventHandle,
    BotsExternalEvent, BotsViewEvent, ThreadActivity,
};
pub use forms::BotWorker;
pub use state::{
    BotClickTarget, BotWorkspaceTab, BotsUiState, ProfileBundle, ProfileSection, RightPanelCardKey,
    RightPanelCardVisibility, RightTab, BotHistoryEntry,
};
pub use chrome::{compute_responsive_layout, BotsResponsiveLayout};
pub use view::{BotChatSlotRenderer, BotsView, BotsViewEventHandler};
pub use thread_tab::{session_is_closable, sorted_active_sessions};
pub use projection::{
    BotThreadProjection, BotWorkingOnProjection, ProjectedBotThread,
    ThreadDotKind,
};
