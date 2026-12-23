//! Thin compatibility re-export shim for unified [`crate::chat::engine`] parity tests.

pub use crate::chat::engine::{
    fork_target_spec, load_conversation_history_messages, parse_own_command, resolve_fork_point,
    strip_for_edit, DeliveryStatus, LoadedHistory, OwnCommand,
};

#[cfg(test)]
use {
    crate::chat::engine::{AgentKind, ChatSessionState, Effect},
    mt_gpui_chat::model::{
        capabilities::ChatMcpServerStatus,
        mcp_panel::{McpAction, McpSourceKind},
        reply::with_reply,
        types::{ChatPermission, ModelChoice},
    },
    serde_json::{json, Value},
};
#[cfg(test)]
fn now_ms_u64() -> u64 { ChatSessionState::now_ms_u64() }

#[cfg(test)]
mod equiv_audit_tests;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod ported_parity_tests;
