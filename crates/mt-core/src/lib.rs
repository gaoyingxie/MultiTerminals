//! UI-agnostic backend core for MultiTerminals.
//!
//! Everything here was extracted from `src/` with its API and tests
//! intact, minus the Tauri coupling: the shell-specific event forwarding lives
//! behind [`events::EventSink`], and the OS-plugin calls behind
//! [`platform::PlatformOps`]. The Tauri shell and the GPUI shell both consume
//! this crate; neither is referenced from here.

pub use mt_host::{
    agent_kind, agent_policy, agent_wire, execution_policy, fs_atomic, host_spi, lock, log, paths,
    which,
};

pub mod agent_host;
pub mod agent_process;
pub mod agent_session;
pub mod agents;
pub mod chat;
pub mod chat_delivery;
pub mod chat_process;
pub mod chat_visuals;
pub mod codex_session;
pub mod events;
pub mod git;
pub mod handoff;
pub mod job;
pub mod launch_spec;
pub mod openers;
pub mod orchestration;
mod orchestration_bot_sync;
pub mod paste;
pub mod pi_at_rest;
pub mod pi_auth;
pub mod pi_ext;
pub mod pi_resources;
pub mod pi_session;
pub mod pi_title;
pub mod pi_updates;
pub mod pipe_client;
pub mod platform;
pub mod pty_client;
pub mod review;
pub mod runtime;
pub mod state;
pub mod shell;
pub mod single_instance;
pub mod state_file;
pub mod types;
pub mod update;
