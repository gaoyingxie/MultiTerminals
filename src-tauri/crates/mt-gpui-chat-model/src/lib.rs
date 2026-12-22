//! UI-agnostic protocol, state model, message types and visual directive parser
//! for Pi / Claude / Codex chat.
//!
//! This crate has zero GPUI / UI / theme / markdown dependencies so downstream
//! crates (such as `mt-gpui-visual` or protocol consumers) can depend on chat
//! data structures without pulling in the heavy GPUI view layer.

pub mod message;
pub mod model;
pub mod subagent;
pub mod visual;

pub use message::{format_timestamp, ChatMessage, MessageStatus, Role};
pub use visual::{
    is_valid_visual_filename, parse_visual_directive_line, parse_visual_directives,
    VisualDirective, MAX_VISUALS_PER_MESSAGE,
};
