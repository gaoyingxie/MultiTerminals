//! Faithfully ported 0.9.9 TypeScript pure-logic tests against current GPUI Rust APIs.
//!
//! Oracle: `tests/test-*.ts`.
//! Failing tests here represent real semantic divergences between current Rust
//! behavior and the 0.9.9 oracle; do not weaken assertions.

mod signin;
mod at_rest;
mod tasks;
mod delivery;
mod send_evidence;
mod queue_hold;
mod send;
mod capabilities;
mod resources;
mod continuation;
mod tool_run;
mod turns;
mod journal;
mod context;
mod images;
mod mcp_panel;
mod reply;
mod row_text;
mod visuals;
mod rpc;
