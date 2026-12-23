use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use mt_host::log::log;
use mt_plugin_bots::types::BotStatus;

use super::{BOT_GROUPS_STORE_VERSION, GROUPS_INDEX_FILE};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotGroupReplyMode {
    #[default]
    Bot,
    All,
    Mentions,
}

impl BotGroupReplyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bot => "bot",
            Self::All => "all",
            Self::Mentions => "mentions",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bot" => Some(Self::Bot),
            "all" => Some(Self::All),
            "mentions" => Some(Self::Mentions),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupMember {
    pub bot_id: String,
    pub session_id: String,
    pub joined_at: u64,
    #[serde(default)]
    pub last_seen_sequence: u64,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Deterministic persistent session identifier for a `(group, bot)` membership.
pub fn group_member_session_id(group_id: &str, bot_id: &str) -> String {
    format!("bgrp-{group_id}-{bot_id}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroup {
    pub id: String,
    pub name: String,
    pub home_path: String,
    pub reply_mode: BotGroupReplyMode,
    #[serde(default)]
    pub default_bot_id: Option<String>,
    #[serde(default)]
    pub members: Vec<BotGroupMember>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub last_sequence: u64,
    #[serde(default)]
    pub stopped_through_sequence: u64,
    #[serde(default)]
    pub allow_peer_mentions: bool,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotGroupMessageAuthor {
    Owner,
    Bot,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotGroupTurnState {
    Queued,
    Running,
    Completed,
    Stopped,
    Failed,
}

impl BotGroupTurnState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Stopped | Self::Failed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupMessage {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_message_id: Option<String>,
    pub sequence: u64,
    pub author: BotGroupMessageAuthor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_name: Option<String>,
    pub text: String,
    #[serde(default)]
    pub hop_count: u8,
    pub created_at: u64,
    #[serde(flatten, default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupTurn {
    pub operation_id: String,
    pub group_id: String,
    pub bot_id: String,
    pub session_id: String,
    pub sequence: u64,
    pub revision: u64,
    #[serde(default)]
    pub hop_count: u8,
    pub state: BotGroupTurnState,
    pub created_at: u64,
    pub updated_at: u64,
}

/// On-disk representation of `<user_data>/bots/groups.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotGroupsFile {
    pub version: u32,
    pub groups: Vec<BotGroup>,
    pub preserved_raw: Vec<serde_json::Value>,
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Default for BotGroupsFile {
    fn default() -> Self {
        Self {
            version: BOT_GROUPS_STORE_VERSION,
            groups: Vec::new(),
            preserved_raw: Vec::new(),
            extra: serde_json::Map::new(),
        }
    }
}

impl Serialize for BotGroupsFile {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut encoded = Vec::with_capacity(self.groups.len() + self.preserved_raw.len());
        for group in &self.groups {
            encoded.push(serde_json::to_value(group).map_err(serde::ser::Error::custom)?);
        }
        encoded.extend(self.preserved_raw.iter().cloned());
        let mut map = self.extra.clone();
        map.insert("version".into(), serde_json::Value::from(self.version));
        map.insert("groups".into(), serde_json::Value::Array(encoded));
        serde_json::Value::Object(map).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BotGroupsFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut map = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
        let version = map
            .remove("version")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(BOT_GROUPS_STORE_VERSION);
        let (mut groups, mut preserved_raw) = (Vec::new(), Vec::new());
        match map.remove("groups") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Array(arr)) => {
                for (idx, item) in arr.into_iter().enumerate() {
                    match serde_json::from_value::<BotGroup>(item.clone()) {
                        Ok(group) => groups.push(group),
                        Err(err) => {
                            log(
                                "groups",
                                &format!("preserving unreadable {GROUPS_INDEX_FILE}.groups[{idx}]"),
                                Some(&err.to_string()),
                            );
                            preserved_raw.push(item);
                        }
                    }
                }
            }
            Some(other) => {
                log("groups", "unexpected non-array field groups.json.groups, ignoring", Some(&other.to_string()));
            }
        }
        Ok(Self { version, groups, preserved_raw, extra: map })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupMessagesPage {
    pub messages: Vec<BotGroupMessage>,
    pub total: usize,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_sequence: Option<u64>,
    pub skipped_corrupt_lines: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupDeltaContext {
    pub text: String,
    pub included_sequences: Vec<u64>,
    pub dropped_messages: usize,
    pub group_md_truncated: bool,
    pub total_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupMemberStatus {
    pub bot_id: String,
    pub name: String,
    pub status: BotStatus,
}

#[derive(Debug, Clone, Default)]
pub struct CreateBotGroupInput {
    pub name: String,
    pub reply_mode: BotGroupReplyMode,
    pub default_bot_id: Option<String>,
    pub member_bot_ids: Vec<String>,
    pub allow_peer_mentions: Option<bool>,
    pub group_md: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateBotGroupInput {
    pub name: Option<String>,
    pub reply_mode: Option<BotGroupReplyMode>,
    pub default_bot_id: Option<Option<String>>,
    pub allow_peer_mentions: Option<bool>,
    pub group_md: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ReserveGroupTurnsInput {
    pub group_id: String,
    pub expected_revision: u64,
    pub client_message_id: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupTurnReservation {
    pub group_id: String,
    pub revision: u64,
    pub message: BotGroupMessage,
    pub turns: Vec<BotGroupTurn>,
    pub deduplicated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopGroupResult {
    pub group_id: String,
    pub new_revision: u64,
    pub stopped_through_sequence: u64,
    pub running_session_ids_to_abort: Vec<String>,
    pub stopped_queued_count: usize,
    pub stopped_running_count: usize,
}

#[derive(Debug, Clone)]
pub struct PeerMentionRelayInput {
    pub group_id: String,
    pub source_bot_id: String,
    pub source_sequence: u64,
    pub source_revision: u64,
    pub current_hop: u8,
    pub reply_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerRelaySkipReason {
    Disabled,
    MaxHopsReached,
    StoppedOrStaleRevision,
    NoEligibleMentions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerMentionRelayResult {
    pub turns: Vec<BotGroupTurn>,
    pub skipped_reason: Option<PeerRelaySkipReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupArtifactEntry {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupArtifactContent {
    pub rel_path: String,
    pub content: Option<String>,
    pub binary: bool,
    pub size: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupError {
    NotFound(String),
    InvalidInput(String),
    RevisionConflict { group_id: String, expected: u64, actual: u64 },
    AlreadyMember { group_id: String, bot_id: String },
    MemberNotFound { group_id: String, bot_id: String },
    PathViolation(String),
    Io(String),
}

impl fmt::Display for GroupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "bot group not found: '{id}'"),
            Self::InvalidInput(msg) => write!(f, "invalid group input: {msg}"),
            Self::RevisionConflict { group_id, expected, actual } => write!(
                f,
                "revision conflict for group '{group_id}': expected revision {expected}, actual revision {actual}"
            ),
            Self::AlreadyMember { group_id, bot_id } => {
                write!(f, "bot '{bot_id}' is already a member of group '{group_id}'")
            }
            Self::MemberNotFound { group_id, bot_id } => {
                write!(f, "bot '{bot_id}' is not a member of group '{group_id}'")
            }
            Self::PathViolation(msg) => write!(f, "group path violation: {msg}"),
            Self::Io(msg) => write!(f, "group I/O error: {msg}"),
        }
    }
}

impl std::error::Error for GroupError {}

impl From<GroupError> for String {
    fn from(err: GroupError) -> Self {
        err.to_string()
    }
}
