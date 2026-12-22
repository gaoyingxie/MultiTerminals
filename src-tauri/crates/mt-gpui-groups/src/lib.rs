//! GPUI Views for the Bot Groups plugin, wired directly to `mt-plugin-groups`
//! (no Tauri, no JSON `plugin_invoke`).
//!
//! Layers:
//!
//! - [`model`] — pure domain helpers ported 1:1 from
//!   `src/plugins/groups/model.ts` (mention parsing/autocomplete, responder
//!   previews, reverse-page merging, round grouping, activity copy, artifact
//!   path validation).
//! - [`backend`] — direct backend adapter over `GroupsService` (live turn
//!   dispatch) or `GroupManager` (store-only, real files without a runner).
//! - [`state`] — GPU-free view state (sidebar, per-group timeline, composer,
//!   mention picker, charter/artifacts drawer, create/rename/delete forms).
//! - [`view`] — the GPUI entity (`GroupsView`) rendering the sidebar, group
//!   timeline with `mt-gpui-chat` markdown, composer with `@mention`
//!   autocomplete, members/routing settings, and the GROUP.md/artifacts panel.

pub mod avatar;
pub mod mascots;
pub mod backend;
pub mod model;
pub mod state;
pub mod view;
pub use backend::{
    BackendMode, CreateGroupRequest, GroupsBackend, MessagesPage, SendOutcome, StopOutcome,
    UpdateGroupRequest,
};
pub use avatar::{
    avatar_face_text, bot_fallback_initials, group_faces, parse_bot_avatar, resolve_bot_avatar,
    resolve_group_avatar, GroupFace, ParsedBotAvatar, ResolvedGroupAvatar,
};
pub use mascots::{decode_upload_avatar_image, mascot_image, mascot_svg};
pub use model::{
    bot_name_for, describe_group_activity, extract_mention_query, filter_mention_candidates,
    format_artifact_size, format_message_author_label, format_reply_mode_label,
    format_turn_state_label, group_messages_into_rounds, insert_mention, insert_mention_quoted,
    join_artifact_path,
    make_client_message_id, member_metas_for_group, merge_group_messages, parent_artifact_dir,
    parse_group_mentions, reply_mode_description, reply_mode_short_label,
    resolve_expected_responders, sort_group_artifact_entries, validate_group_artifact_rel_path,
    validate_group_md, validate_group_message, validate_group_name, validate_new_group,
    BotGroupReplyCard, BotGroupRound, ExpectedRespondersResult, InsertMentionResult, MemberMeta,
    MentionCandidate, MentionMatchKind, MentionQueryMatch, RoundKind,
};
pub use state::{
    sidebar_rows_for, DrawerTab, GroupChatState, GroupDotState, GroupFilesState, GroupsUiState,
    MentionPickerState, NewGroupDraft, RenameDraft, SidebarGroupRow,
};
pub use view::{
    render_groups_sidebar_section, GroupsSidebarRenderOpts, GroupsView, GroupsViewEvent,
};

/// Re-exported wire types so hosts can build state without depending on
/// `mt-plugin-groups` directly.
pub use mt_plugin_groups::groups as group_types;
