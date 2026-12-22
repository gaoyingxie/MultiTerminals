//! Protocol, model, markdown and GPUI view layer for Pi / Claude / Codex chat.
//!
//! The `model` modules stay UI-agnostic (no GPUI, no Tauri): they hold the
//! deterministic readers and state helpers ported from the TypeScript renderer.
//! `markdown` parses chat markdown into renderable blocks with a block-level
//! streaming cache, and `view` holds the GPUI chat surface built on top of it.

pub mod markdown;
pub use mt_gpui_chat_model::model;
pub mod view;

#[cfg(test)]
mod ported_tests;
