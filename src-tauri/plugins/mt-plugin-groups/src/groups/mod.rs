//! Multi-bot group chat ("Bot Group") core persistence, artifact sandbox,
//! mention routing, delta-context assembly, and reliable turn scheduler.

mod manager;
mod paths;
mod relay;
mod store;
mod types;

#[cfg(test)]
mod groups_tests;

use mt_plugin_bots::types::BOTS_STORE_VERSION;

/// Schema version for `<user_data>/bots/groups.json`.
pub const BOT_GROUPS_STORE_VERSION: u32 = BOTS_STORE_VERSION;
/// Default reverse-pagination page size for `messages.jsonl`.
pub const DEFAULT_GROUP_MESSAGE_PAGE_SIZE: usize = 40;
/// Default byte budget for `build_group_delta_context` (24 KiB).
pub const DEFAULT_DELTA_CONTEXT_BUDGET_BYTES: usize = 24 * 1024;
/// Maximum bytes allocated to `GROUP.md` inside a delta context.
pub const MAX_GROUP_MD_BYTES: usize = 6 * 1024;
/// Hard-coded anti-loop ceiling for bot-to-bot `@mention` relays (0 -> 1 -> 2).
pub const MAX_PEER_MENTION_HOPS: u8 = 2;
/// Maximum size in bytes of `GROUP.md` or any single group artifact file.
pub const MAX_GROUP_ARTIFACT_FILE_BYTES: u64 = 512 * 1024;
/// Maximum entries returned by a single `list_artifacts` call.
pub const MAX_GROUP_ARTIFACT_LIST_ENTRIES: usize = 500;

pub(crate) const GROUPS_INDEX_FILE: &str = "groups.json";
pub(crate) const GROUPS_DIR_NAME: &str = "groups";
pub(crate) const GROUP_MD_FILE: &str = "GROUP.md";
pub(crate) const ARTIFACTS_DIR_NAME: &str = "artifacts";
pub(crate) const MESSAGES_FILE_NAME: &str = "messages.jsonl";

pub use manager::GroupManager;
pub use paths::{ensure_path_inside_groups_root, validate_group_id};
pub use relay::{
    build_group_delta_context, can_dispatch_turn, parse_mentions, resolve_target_members,
};
pub use store::{
    append_group_message_to, read_all_group_messages_from, read_group_messages_page_from,
    BotGroupStore,
};
pub use types::{
    group_member_session_id, BotGroup, BotGroupArtifactContent, BotGroupArtifactEntry,
    BotGroupMember, BotGroupMessage, BotGroupMessageAuthor, BotGroupMessagesPage,
    BotGroupReplyMode, BotGroupTurn, BotGroupTurnState, BotGroupsFile, CreateBotGroupInput,
    GroupDeltaContext, GroupError, GroupMemberStatus, GroupTurnReservation, PeerMentionRelayInput,
    PeerMentionRelayResult, PeerRelaySkipReason, ReserveGroupTurnsInput, StopGroupResult,
    UpdateBotGroupInput,
};
