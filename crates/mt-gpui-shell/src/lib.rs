//! Pure, UI-agnostic shell parity models for the GPUI MultiTerminals shell.
//!
//! Everything in this crate is deterministic and testable without a GPUI window,
//! a webview or a network connection. `mt-gpui-app` wires these models to the
//! actual interface next:
//!
//! - [`shell_settings`] — persisted [`mt_core::types::Settings`] through the
//!   existing atomic `workspace.json` API, with clamping and safe defaults.
//! - [`notifications`] — the four-gate notification policy ported from
//!   `src/renderer/notify-policy.ts`, channel/sound decisions, attention keys and
//!   per-key dedupe tracking.
//! - [`update`] — a testable wrapper and state machine around
//!   `mt_core::update`, with the dialog strings the app shows.
//! - [`menu`] — typed English menu definitions for the desktop menu bar and the
//!   settings/notification/context menus.
//! - [`shortcuts`] — the keyboard shortcut table and a `Mod+Shift+P`-style parser
//!   plus key-event matching.
//! - [`window`] — window title formatting, attention helpers and platform
//!   capability probes.

pub mod menu;
pub mod notifications;
pub mod shell_settings;
pub mod shortcuts;
pub mod update;
pub mod window;
