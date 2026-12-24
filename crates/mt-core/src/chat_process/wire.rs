//! Wire protocol framing helpers for Codex JSON-RPC and Claude stream-json handshakes.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::spec::codex_policy;
use super::ChatProcessSpec;

/// Codex's launch line: the app-server on this process's pipes.
pub(super) const CODEX_APP_SERVER: [&str; 3] = ["app-server", "--listen", "stdio://"];

/// The half of Codex's handshake that has no answer.
pub(super) const CODEX_INITIALIZED: &str = r#"{"jsonrpc":"2.0","method":"initialized"}"#;

/// Claude control-channel initialize frame. The CLI only offers permission prompts to a host that sends it; without it --permission-prompt-tool=stdio silently denies tools.
pub(super) const CLAUDE_INITIALIZE: &str =
    r#"{"type":"control_request","request_id":"initialize","request":{"subtype":"initialize","hooks":{}}}"#;

/// Codex's handshake request. Who is asking is informational — Codex gates nothing on it — but `experimentalApi` is what unlocks the thread methods this app uses.
pub(super) fn codex_initialize(id: u64) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "multi-terminals",
                "title": "MultiTerminals",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": { "experimentalApi": true },
        },
    })
}

/// The request that puts a headless Codex on its thread: the one `session_id` names when the spec says it exists (`fresh: false`), a new one otherwise. Anything that is not a thread id cannot be resumed, so it starts a thread instead of asking Codex for a rollout it cannot have.
pub(super) fn codex_thread_request(id: u64, spec: &ChatProcessSpec, instructions: Option<&str>) -> Value {
    codex_thread_request_with_options(
        id,
        spec,
        instructions,
        None,
        crate::execution_policy::SessionExecutionPolicy::Full,
    )
}

pub(super) fn codex_thread_request_with_options(
    id: u64,
    spec: &ChatProcessSpec,
    instructions: Option<&str>,
    mcp_config: Option<&serde_json::Map<String, Value>>,
    policy: crate::execution_policy::SessionExecutionPolicy,
) -> Value {
    let (approval_policy, sandbox) = match policy {
        crate::execution_policy::SessionExecutionPolicy::Full => {
            codex_policy(spec.permission.as_deref())
        }
        crate::execution_policy::SessionExecutionPolicy::ReadOnly
        | crate::execution_policy::SessionExecutionPolicy::MemoryOnly => {
            ("on-request", "read-only")
        }
    };
    let mut params = serde_json::Map::new();
    params.insert("cwd".into(), spec.cwd.clone().into());
    if let Some(model) = &spec.model {
        params.insert("model".into(), model.clone().into());
    }
    params.insert("approvalPolicy".into(), approval_policy.into());
    params.insert("sandbox".into(), sandbox.into());
    if let Some(text) = instructions {
        params.insert("developerInstructions".into(), text.into());
    }
    let resume = spec
        .session_id
        .as_deref()
        .filter(|id| spec.fresh == Some(false) && crate::agent_session::is_agent_session_id(id));
    let method = match resume {
        Some(thread_id) => {
            params.insert("threadId".into(), thread_id.into());
            "thread/resume"
        }
        None => {
            params.insert("ephemeral".into(), false.into());
            if let Some(cfg) = mcp_config.filter(|m| !m.is_empty()) {
                params.insert("config".into(), Value::Object(cfg.clone()));
            }
            "thread/start"
        }
    };
    serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// A user turn on `thread_id`. The model and the effort are not repeated here: the thread took them when it started, and a turn's overrides stick to the thread — a model someone picked in the worker's own tab would be undone by the next orchestrator message.
pub(super) fn codex_turn_request(id: &str, thread_id: &str, text: &str) -> Value {
    codex_turn_request_with_images(id, thread_id, text, &[])
}

/// A user turn that may carry base64 images alongside optional text. Image inputs use Codex's `data:` URL shape (`{"type":"image","url":...}`); an image-only turn omits the empty text block.
pub(super) fn codex_turn_request_with_images(
    id: &str,
    thread_id: &str,
    text: &str,
    images: &[PromptImage],
) -> Value {
    let mut input = Vec::new();
    if !text.is_empty() || images.is_empty() {
        input.push(serde_json::json!({
            "type": "text",
            "text": text,
            "text_elements": [],
        }));
    }
    for image in images {
        input.push(serde_json::json!({
            "type": "image",
            "url": format!("data:{};base64,{}", image.mime_type, image.data),
        }));
    }
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "turn/start",
        "params": {
            "threadId": thread_id,
            "input": input,
        },
    })
}

/// One image carried by a user prompt (base64 data + MIME type). Shared by the shell's chat surfaces; each agent's wire protocol gets its own encoding inside [`send_prompt_with_images`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptImage {
    /// Base64-encoded bytes without a data URL prefix.
    pub data: String,
    /// MIME type such as `image/png`.
    pub mime_type: String,
}
/// What `CLAUDE_CODE_MODEL_CAPABILITIES` becomes for a chat process.
/// Claude 2.1.x can announce mid-conversation `tool_addition` blocks that the gateway
/// rejects with 422; disabling that one capability keeps tool use and approvals working.
/// Our model wildcard entry is appended last so it wins over earlier user overrides.
pub(super) fn claude_capability_env(existing: Option<&str>) -> String {
    const CAPABILITY: &str = "-mid_conv_tool_change";
    match existing.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => format!("{};*={CAPABILITY}", value.trim_end_matches(';')),
        None => format!("*={CAPABILITY}"),
    }
}

/// Encode a Pi or Claude user prompt payload with optional base64 images.
pub(super) fn prompt_payload(
    agent: super::spec::Agent,
    uuid_prefix: &str,
    text: &str,
    images: &[PromptImage],
) -> Value {
    match agent {
        super::spec::Agent::Claude => {
            let content = if images.is_empty() {
                serde_json::json!(text)
            } else {
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(serde_json::json!({ "type": "text", "text": text }));
                }
                for image in images {
                    blocks.push(serde_json::json!({
                        "type": "image",
                        "source": { "type": "base64", "media_type": image.mime_type, "data": image.data },
                    }));
                }
                Value::Array(blocks)
            };
            serde_json::json!({
                "type": "user",
                "uuid": crate::state::mint_id(uuid_prefix),
                "message": { "role": "user", "content": content },
                "parent_tool_use_id": Value::Null,
            })
        }
        super::spec::Agent::Pi | super::spec::Agent::Codex => {
            let mut payload = serde_json::json!({ "type": "prompt", "message": text });
            if matches!(agent, super::spec::Agent::Pi) {
                payload["streamingBehavior"] = Value::String("followUp".into());
            }
            if !images.is_empty() {
                payload["images"] = Value::Array(
                    images
                        .iter()
                        .map(|img| serde_json::json!({ "type": "image", "data": img.data, "mimeType": img.mime_type }))
                        .collect(),
                );
            }
            payload
        }
    }
}

