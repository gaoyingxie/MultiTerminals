//! Pure, GPU-free UI state for the Groups plugin: group list, per-group chat
//! timeline state, mention picker, composer drafts, charter/artifacts drawer,
//! and create/rename/delete forms backed by [`mt_gpui_ui::form`].

use std::collections::{HashMap, HashSet};

use mt_gpui_ui::form::{FormState, ValidateForm, ValidationErrors};
use mt_plugin_bots::types::{BotRecord, BotStatus};
use mt_plugin_groups::groups::{
    BotGroup, BotGroupArtifactContent, BotGroupArtifactEntry, BotGroupMessage,
    BotGroupMessageAuthor, BotGroupReplyMode, BotGroupTurn, BotGroupTurnState,
};

use crate::backend::{
    BackendMode, CreateGroupRequest, MessagesPage, SendOutcome, StopOutcome, UpdateGroupRequest,
};
use crate::model::{
    describe_group_activity, extract_mention_query, filter_mention_candidates,
    group_messages_into_rounds, insert_mention_quoted, is_turn_active, make_client_message_id,
    member_metas_for_group, merge_group_messages, parent_artifact_dir, reply_mode_short_label,
    resolve_expected_responders, sort_group_artifact_entries, validate_group_md,
    validate_group_message, validate_group_name, validate_new_group, BotGroupRound,
    ExpectedRespondersResult, InsertMentionResult, MemberMeta, MentionCandidate, MentionQueryMatch,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupChatState {
    pub messages: Vec<BotGroupMessage>,
    pub turns: Vec<BotGroupTurn>,
    pub total: usize,
    pub has_more: bool,
    pub next_before_sequence: Option<u64>,
    pub loading: bool,
    pub loading_older: bool,
    pub sending: bool,
    pub stopping: bool,
    pub loaded_once: bool,
    pub revision: u64,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DrawerTab {
    #[default]
    Charter,
    Artifacts,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GroupFilesState {
    pub open: bool,
    pub tab: DrawerTab,
    pub charter_loaded: bool,
    pub charter_loading: bool,
    pub charter_saving: bool,
    pub charter_original: String,
    pub charter_draft: String,
    pub charter_error: Option<String>,
    pub charter_saved_notice: bool,
    pub current_dir: String,
    pub dir_entries: HashMap<String, Vec<BotGroupArtifactEntry>>,
    pub dir_loading: bool,
    pub dir_error: Option<String>,
    pub selected_path: Option<String>,
    pub file_data: Option<BotGroupArtifactContent>,
    pub file_draft: String,
    pub file_loading: bool,
    pub file_saving: bool,
    pub file_saved_notice: bool,
    pub file_error: Option<String>,
    pub new_file_open: bool,
    pub new_file_path: String,
    pub new_file_error: Option<String>,
    pub confirm_delete_path: Option<String>,
    pub deleting: bool,
}

impl GroupFilesState {
    pub fn charter_dirty(&self) -> bool {
        self.charter_draft != self.charter_original
    }

    pub fn artifact_dirty(&self) -> bool {
        self.file_data
            .as_ref()
            .is_some_and(|d| !d.binary && self.file_draft != d.content.as_deref().unwrap_or(""))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MentionPickerState {
    pub query: Option<MentionQueryMatch>,
    pub candidates: Vec<MentionCandidate>,
    pub selected_idx: usize,
    pub cursor: usize,
}

impl MentionPickerState {
    pub fn is_open(&self) -> bool {
        self.query.is_some() && !self.candidates.is_empty()
    }

    pub fn selected(&self) -> Option<&MentionCandidate> {
        (!self.candidates.is_empty())
            .then(|| self.candidates.get(self.selected_idx % self.candidates.len()))
            .flatten()
    }

    pub fn close(&mut self) {
        self.query = None;
        self.candidates.clear();
        self.selected_idx = 0;
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.candidates.is_empty() {
            self.selected_idx = 0;
            return;
        }
        let len = self.candidates.len() as isize;
        self.selected_idx = (self.selected_idx as isize + delta).rem_euclid(len) as usize;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewGroupDraft {
    pub open: bool,
    pub name: String,
    pub selected_member_ids: Vec<String>,
    pub reply_mode: BotGroupReplyMode,
    pub default_bot_id: Option<String>,
    pub allow_peer_mentions: bool,
    pub submitting: bool,
    pub error: Option<String>,
}

impl ValidateForm for NewGroupDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        if let Err(msg) = validate_group_name(&self.name) {
            errs.add("name", msg);
        }
        if !self.selected_member_ids.iter().any(|id| !id.trim().is_empty()) {
            errs.add("members", "Select at least one bot member.");
        }
    }
}

impl NewGroupDraft {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Open a fresh New Group modal pre-selecting the first 2 bots and first as default.
    pub fn open_for_bots(bots: &[BotRecord]) -> Self {
        let selected_member_ids: Vec<String> = bots.iter().take(2).map(|b| b.id.clone()).collect();
        let default_bot_id = selected_member_ids.first().cloned();
        Self { open: true, selected_member_ids, default_bot_id, ..Self::default() }
    }

    pub fn form_state(&self) -> FormState<Self> {
        FormState::new(self.clone())
    }

    pub fn toggle_member(&mut self, bot_id: &str) {
        if let Some(pos) = self.selected_member_ids.iter().position(|id| id == bot_id) {
            self.selected_member_ids.remove(pos);
            if self.default_bot_id.as_deref() == Some(bot_id) {
                self.default_bot_id = self.selected_member_ids.first().cloned();
            }
        } else {
            self.selected_member_ids.push(bot_id.to_string());
            if self.default_bot_id.is_none() {
                self.default_bot_id = Some(bot_id.to_string());
            }
        }
        self.error = None;
    }

    pub fn ensure_default_in_members(&mut self) {
        let valid = self
            .default_bot_id
            .as_deref()
            .is_some_and(|id| self.selected_member_ids.iter().any(|m| m == id));
        if !valid {
            self.default_bot_id = self.selected_member_ids.first().cloned();
        }
    }

    pub fn build_request(&self) -> Result<CreateGroupRequest, String> {
        let mut form = self.form_state();
        if let Err(errs) = form.try_submit() {
            if let Some(msg) = errs.get("name").or_else(|| errs.get("members")) {
                return Err(msg.clone());
            }
        }
        let (name, member_bot_ids) = validate_new_group(&self.name, &self.selected_member_ids)?;
        let default_bot_id = self
            .default_bot_id
            .as_deref()
            .filter(|id| member_bot_ids.iter().any(|m| m == id))
            .map(str::to_string)
            .or_else(|| member_bot_ids.first().cloned());
        Ok(CreateGroupRequest {
            name,
            reply_mode: Some(self.reply_mode),
            default_bot_id,
            member_bot_ids,
            allow_peer_mentions: Some(self.allow_peer_mentions),
            group_md: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameDraft {
    pub group_id: String,
    pub value: String,
    pub saving: bool,
    pub error: Option<String>,
}

impl ValidateForm for RenameDraft {
    fn validate(&self, errs: &mut ValidationErrors) {
        if let Err(msg) = validate_group_name(&self.value) {
            errs.add("name", msg);
        }
    }
}

impl RenameDraft {
    pub fn form_state(&self) -> FormState<Self> {
        FormState::new(self.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupDotState {
    Running,
    Stopped,
    Active,
    Paused,
}

impl GroupDotState {
    pub fn label(self) -> &'static str {
        match self {
            GroupDotState::Running => "Replying",
            GroupDotState::Stopped => "Stopped",
            GroupDotState::Active => "Active",
            GroupDotState::Paused => "No active members",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarGroupRow {
    pub group_id: String,
    pub name: String,
    pub member_count: usize,
    pub active_member_count: usize,
    pub reply_mode: BotGroupReplyMode,
    pub dot_state: GroupDotState,
    pub activity: String,
    pub is_active: bool,
}

impl SidebarGroupRow {
    pub fn member_label(&self) -> String {
        format!("{} member{}", self.member_count, if self.member_count == 1 { "" } else { "s" })
    }

    pub fn subtitle(&self) -> String {
        format!("{} · {}", self.member_label(), reply_mode_short_label(self.reply_mode))
    }

    pub fn row_title(&self) -> String {
        format!("{} ({})", self.name, self.member_label())
    }

    pub fn dot_title(&self) -> String {
        match self.dot_state {
            GroupDotState::Running => "Replying".to_string(),
            GroupDotState::Stopped => "Stopped".to_string(),
            GroupDotState::Active => format!(
                "{} active member{}",
                self.active_member_count,
                if self.active_member_count == 1 { "" } else { "s" }
            ),
            GroupDotState::Paused => "No active members".to_string(),
        }
    }
}

pub fn sidebar_rows_for(
    groups: &[BotGroup],
    bots: &[BotRecord],
    active_group_id: Option<&str>,
    active_running_group_ids: &HashSet<String>,
) -> Vec<SidebarGroupRow> {
    groups
        .iter()
        .map(|group| {
            let is_running = active_running_group_ids.contains(&group.id);
            let is_stopped = !is_running
                && group.last_sequence > 0
                && group.stopped_through_sequence >= group.last_sequence;
            let active_member_count = group
                .members
                .iter()
                .filter(|m| {
                    bots.iter()
                        .find(|b| b.id == m.bot_id)
                        .is_some_and(|b| b.status == BotStatus::Active)
                })
                .count();
            let dot_state = if is_running {
                GroupDotState::Running
            } else if is_stopped {
                GroupDotState::Stopped
            } else if active_member_count > 0 {
                GroupDotState::Active
            } else {
                GroupDotState::Paused
            };
            SidebarGroupRow {
                group_id: group.id.clone(),
                name: group.name.clone(),
                member_count: group.members.len(),
                active_member_count,
                reply_mode: group.reply_mode,
                dot_state,
                activity: describe_group_activity(group, &[]),
                is_active: active_group_id == Some(group.id.as_str()),
            }
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct GroupsUiState {
    pub groups: Vec<BotGroup>,
    pub bots: Vec<BotRecord>,
    pub selected_group_id: Option<String>,
    pub group_states: HashMap<String, GroupChatState>,
    pub drafts: HashMap<String, String>,
    pub mention: MentionPickerState,
    pub files_states: HashMap<String, GroupFilesState>,
    pub new_group: NewGroupDraft,
    pub rename: Option<RenameDraft>,
    pub settings_open: bool,
    pub delete_confirm_id: Option<String>,
    pub deleting_group: bool,
    pub status_error: Option<String>,
    pub notice: Option<String>,
    pub backend_mode: BackendMode,
    pub sending_counter: u64,
    pub pending_client_ids: HashMap<String, String>,
}

impl GroupsUiState {
    pub fn new(backend_mode: BackendMode) -> Self {
        Self {
            groups: Vec::new(),
            bots: Vec::new(),
            selected_group_id: None,
            group_states: HashMap::new(),
            drafts: HashMap::new(),
            mention: MentionPickerState::default(),
            files_states: HashMap::new(),
            new_group: NewGroupDraft::default(),
            rename: None,
            settings_open: false,
            delete_confirm_id: None,
            deleting_group: false,
            status_error: None,
            notice: None,
            backend_mode,
            sending_counter: 0,
            pending_client_ids: HashMap::new(),
        }
    }

    pub fn close_any_modal(&mut self) -> bool {
        if self.new_group.open {
            self.new_group.open = false;
            return true;
        }
        if self.delete_confirm_id.is_some() {
            self.delete_confirm_id = None;
            return true;
        }
        if self.mention.is_open() {
            self.close_mention();
            return true;
        }
        false
    }

    pub fn apply_snapshot(&mut self, groups: Vec<BotGroup>, bots: Vec<BotRecord>) {
        for g in &groups {
            if let Some(st) = self.group_states.get_mut(&g.id) {
                st.revision = st.revision.max(g.revision);
            }
        }
        self.groups = groups;
        self.bots = bots;
        if let Some(sel) = self.selected_group_id.as_deref() {
            if !self.groups.iter().any(|g| g.id == sel) {
                self.selected_group_id = None;
            }
        }
        if self.selected_group_id.is_none() {
            self.selected_group_id = self.groups.first().map(|g| g.id.clone());
        }
    }

    pub fn open_new_group_draft(&mut self) {
        self.new_group = NewGroupDraft::open_for_bots(&self.bots);
    }

    pub fn upsert_group(&mut self, group: BotGroup) {
        if let Some(st) = self.group_states.get_mut(&group.id) {
            st.revision = st.revision.max(group.revision);
        }
        match self.groups.iter_mut().find(|g| g.id == group.id) {
            Some(existing) => *existing = group,
            None => self.groups.push(group),
        }
    }

    pub fn remove_group(&mut self, group_id: &str) {
        self.groups.retain(|g| g.id != group_id);
        self.group_states.remove(group_id);
        self.drafts.remove(group_id);
        self.files_states.remove(group_id);
        self.pending_client_ids.remove(group_id);
        if self.selected_group_id.as_deref() == Some(group_id) {
            self.selected_group_id = self.groups.first().map(|g| g.id.clone());
        }
        if self.delete_confirm_id.as_deref() == Some(group_id) {
            self.delete_confirm_id = None;
        }
        if self.rename.as_ref().is_some_and(|r| r.group_id == group_id) {
            self.rename = None;
        }
        self.mention.close();
    }

    pub fn group(&self, group_id: &str) -> Option<&BotGroup> {
        self.groups.iter().find(|g| g.id == group_id)
    }

    pub fn selected_group(&self) -> Option<&BotGroup> {
        self.selected_group_id.as_deref().and_then(|id| self.group(id))
    }

    pub fn select_group(&mut self, group_id: &str) {
        if self.groups.iter().any(|g| g.id == group_id) {
            self.selected_group_id = Some(group_id.to_string());
        }
        self.mention.close();
        self.settings_open = false;
        self.rename = None;
    }

    pub fn member_metas(&self, group_id: &str) -> Vec<MemberMeta> {
        self.group(group_id)
            .map(|g| member_metas_for_group(g, &self.bots))
            .unwrap_or_default()
    }

    pub fn available_bots_for_group(&self, group_id: &str) -> Vec<&BotRecord> {
        self.group(group_id)
            .map(|g| {
                self.bots
                    .iter()
                    .filter(|b| !g.members.iter().any(|m| m.bot_id == b.id))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn bot(&self, bot_id: &str) -> Option<&BotRecord> {
        self.bots.iter().find(|b| b.id == bot_id)
    }

    pub fn bot_display_name(&self, bot_id: &str) -> String {
        self.bot(bot_id).map(|b| b.name.clone()).unwrap_or_else(|| bot_id.to_string())
    }

    pub fn chat_state(&self, group_id: &str) -> Option<&GroupChatState> {
        self.group_states.get(group_id)
    }

    pub fn ensure_chat_state(&mut self, group_id: &str) -> &mut GroupChatState {
        self.group_states.entry(group_id.to_string()).or_default()
    }

    pub fn group_activity(&self, group_id: &str) -> String {
        let Some(group) = self.group(group_id) else {
            return String::new();
        };
        let turns = self.group_states.get(group_id).map(|s| s.turns.as_slice()).unwrap_or(&[]);
        describe_group_activity(group, turns)
    }

    pub fn has_active_turns(&self, group_id: &str) -> bool {
        self.group_states
            .get(group_id)
            .is_some_and(|s| s.turns.iter().any(|t| is_turn_active(t.state)))
    }

    pub fn sidebar_rows(&self) -> Vec<SidebarGroupRow> {
        let running: HashSet<String> = self
            .group_states
            .iter()
            .filter(|(_, s)| s.turns.iter().any(|t| is_turn_active(t.state)))
            .map(|(id, _)| id.clone())
            .collect();
        let mut rows = sidebar_rows_for(&self.groups, &self.bots, self.selected_group_id.as_deref(), &running);
        for (row, group) in rows.iter_mut().zip(&self.groups) {
            let turns = self.group_states.get(&group.id).map(|s| s.turns.as_slice()).unwrap_or(&[]);
            row.activity = describe_group_activity(group, turns);
        }
        rows
    }

    pub fn rounds_for_group(&self, group_id: &str) -> Vec<BotGroupRound> {
        let Some(state) = self.group_states.get(group_id) else {
            return Vec::new();
        };
        let metas = self.member_metas(group_id);
        group_messages_into_rounds(&state.messages, &state.turns, Some(&metas))
    }

    pub fn draft(&self, group_id: &str) -> &str {
        self.drafts.get(group_id).map(String::as_str).unwrap_or("")
    }

    pub fn set_draft(&mut self, group_id: &str, text: String, cursor_char: usize) {
        let empty = text.trim().is_empty();
        if text.is_empty() {
            self.drafts.remove(group_id);
        } else {
            self.drafts.insert(group_id.to_string(), text);
        }
        if empty {
            self.mention.close();
        } else {
            self.update_mention(group_id, cursor_char);
        }
    }

    pub fn update_mention(&mut self, group_id: &str, cursor_char: usize) {
        let draft = self.draft(group_id).to_string();
        let Some(query) = extract_mention_query(&draft, cursor_char) else {
            self.mention.close();
            return;
        };
        let candidates = filter_mention_candidates(&self.member_metas(group_id), &query.query);
        if candidates.is_empty() {
            self.mention.close();
            return;
        }
        if self.mention.query.as_ref().map(|q| q.start) != Some(query.start)
            || self.mention.selected_idx >= candidates.len()
        {
            self.mention.selected_idx = 0;
        }
        self.mention.query = Some(query);
        self.mention.candidates = candidates;
        self.mention.cursor = cursor_char;
    }

    pub fn move_mention_selection(&mut self, delta: isize) {
        if self.mention.is_open() {
            self.mention.move_selection(delta);
        }
    }

    pub fn accept_mention(&mut self, group_id: &str) -> Option<InsertMentionResult> {
        let query = self.mention.query.clone()?;
        let candidate = self.mention.selected()?.clone();
        let draft = self.draft(group_id).to_string();
        let result = insert_mention_quoted(&draft, query.start, query.end, &candidate.name);
        self.drafts.insert(group_id.to_string(), result.text.clone());
        self.mention.close();
        Some(result)
    }

    pub fn close_mention(&mut self) {
        self.mention.close();
    }

    pub fn composer_can_send(&self, group_id: &str) -> bool {
        self.send_disabled_reason(group_id).is_none()
    }

    pub fn send_disabled_reason(&self, group_id: &str) -> Option<&'static str> {
        let Some(group) = self.group(group_id) else { return Some("Select a group"); };
        if self.chat_state(group_id).is_some_and(|s| s.sending) {
            return Some("Sending…");
        }
        if group.members.is_empty() {
            return Some("Add at least one bot member");
        }
        if self.draft(group_id).trim().is_empty() {
            return Some("Type a message to send.");
        }
        None
    }

    pub fn last_responder_bot_id(&self, group_id: &str) -> Option<String> {
        self.group_states.get(group_id)?.messages.iter().rev().find_map(|m| {
            (m.author == BotGroupMessageAuthor::Bot).then(|| m.bot_id.clone()).flatten()
        })
    }

    pub fn draft_preview(&self, group_id: &str) -> Option<ExpectedRespondersResult> {
        let group = self.group(group_id)?;
        let metas = member_metas_for_group(group, &self.bots);
        let last = self.last_responder_bot_id(group_id);
        Some(resolve_expected_responders(group, self.draft(group_id), &metas, last.as_deref()))
    }

    pub fn client_message_id_for(&mut self, group_id: &str) -> String {
        if let Some(existing) = self.pending_client_ids.get(group_id) {
            return existing.clone();
        }
        self.sending_counter = self.sending_counter.saturating_add(1);
        let id = make_client_message_id(mt_plugin_bots::now_ms(), self.sending_counter);
        self.pending_client_ids.insert(group_id.to_string(), id.clone());
        id
    }

    pub fn begin_send(&mut self, group_id: &str) -> Result<(String, String, u64), String> {
        let text = validate_group_message(self.draft(group_id))?;
        let Some(group) = self.group(group_id) else {
            return Err("Group not found".to_string());
        };
        if group.members.is_empty() {
            return Err("Add at least one bot member".to_string());
        }
        let state_rev = self.group_states.get(group_id).map(|s| s.revision).unwrap_or(0);
        let revision = group.revision.max(state_rev);
        let cid = self.client_message_id_for(group_id);
        let state = self.ensure_chat_state(group_id);
        if state.sending {
            return Err("Already sending".to_string());
        }
        state.sending = true;
        state.error = None;
        Ok((text, cid, revision))
    }

    pub fn apply_latest_page(&mut self, page: MessagesPage) {
        let group_id = page.group_id.clone();
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == group_id) {
            group.revision = page.revision;
        }
        let state = self.ensure_chat_state(&group_id);
        state.messages = merge_group_messages(&state.messages, &page.messages);
        state.turns = if page.turns.is_empty() { page.active_turns } else { page.turns };
        state.total = page.total;
        state.revision = page.revision;
        if !state.loaded_once {
            state.has_more = page.has_more;
            state.next_before_sequence = page.next_before_sequence;
        } else if state.messages.len() >= page.total {
            state.has_more = false;
        }
        state.loaded_once = true;
        state.loading = false;
        state.error = None;
    }

    pub fn apply_older_page(&mut self, group_id: &str, page: MessagesPage) {
        let state = self.ensure_chat_state(group_id);
        state.messages = merge_group_messages(&state.messages, &page.messages);
        state.total = page.total;
        state.has_more = page.has_more;
        state.next_before_sequence = page.next_before_sequence;
        if !page.turns.is_empty() {
            state.turns = page.turns;
        }
        state.loading_older = false;
        state.error = None;
    }

    pub fn apply_page_error(&mut self, group_id: &str, error: String, older: bool) {
        let state = self.ensure_chat_state(group_id);
        state.loading = false;
        if older {
            state.loading_older = false;
        }
        state.error = Some(error);
    }

    pub fn apply_send_outcome(&mut self, outcome: SendOutcome) {
        let group_id = outcome.group_id.clone();
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == group_id) {
            group.revision = outcome.revision;
            group.last_sequence = group.last_sequence.max(outcome.message.sequence);
            group.updated_at = group.updated_at.max(outcome.message.created_at);
        }
        let has_turns = !outcome.turns.is_empty();
        let state = self.ensure_chat_state(&group_id);
        state.messages = merge_group_messages(&state.messages, &[outcome.message]);
        state.revision = outcome.revision;
        for turn in outcome.turns {
            match state.turns.iter_mut().find(|t| t.operation_id == turn.operation_id) {
                Some(existing) => *existing = turn,
                None => state.turns.push(turn),
            }
        }
        state.loaded_once = true;
        state.sending = false;
        state.error = (!outcome.dispatched && has_turns).then(|| {
            "Message saved, but no dispatch backend is attached: bot turns were marked failed."
                .to_string()
        });
        self.drafts.remove(&group_id);
        self.pending_client_ids.remove(&group_id);
        self.mention.close();
    }

    pub fn apply_send_error(&mut self, group_id: &str, error: String) {
        let state = self.ensure_chat_state(group_id);
        state.sending = false;
        state.error = Some(error.clone());
        self.status_error = Some(format!("Failed to send group message: {error}"));
    }

    pub fn apply_stop_outcome(&mut self, outcome: StopOutcome) {
        if let Some(group) = self.groups.iter_mut().find(|g| g.id == outcome.group_id) {
            group.revision = outcome.new_revision;
            group.stopped_through_sequence =
                group.stopped_through_sequence.max(outcome.stopped_through_sequence);
        }
        let state = self.ensure_chat_state(&outcome.group_id);
        state.stopping = false;
        state.revision = outcome.new_revision;
        for turn in &mut state.turns {
            if is_turn_active(turn.state) {
                turn.state = BotGroupTurnState::Stopped;
            }
        }
        self.notice = Some(format!(
            "Stopped {} running and {} queued turn(s).",
            outcome.stopped_running_count, outcome.stopped_queued_count
        ));
    }

    pub fn apply_stop_error(&mut self, group_id: &str, error: String) {
        self.ensure_chat_state(group_id).stopping = false;
        self.status_error = Some(format!("Failed to stop group turns: {error}"));
    }

    pub fn quick_switch_request(&self, group_id: &str, mode: BotGroupReplyMode) -> Option<UpdateGroupRequest> {
        let group = self.group(group_id)?;
        let default_bot_id = (mode == BotGroupReplyMode::Bot).then(|| {
            group
                .default_bot_id
                .clone()
                .or_else(|| group.members.first().map(|m| m.bot_id.clone()))
        });
        Some(UpdateGroupRequest { reply_mode: Some(mode), default_bot_id, ..Default::default() })
    }

    pub fn peer_toggle_request(&self, group_id: &str) -> Option<UpdateGroupRequest> {
        let group = self.group(group_id)?;
        Some(UpdateGroupRequest { allow_peer_mentions: Some(!group.allow_peer_mentions), ..Default::default() })
    }

    pub fn default_bot_request(&self, bot_id: Option<String>) -> UpdateGroupRequest {
        UpdateGroupRequest { default_bot_id: Some(bot_id), ..Default::default() }
    }

    pub fn rename_request(&self, group_id: &str, raw: &str) -> Result<UpdateGroupRequest, String> {
        let name = validate_group_name(raw)?;
        if self.group(group_id).is_none() {
            return Err("Group not found".to_string());
        }
        Ok(UpdateGroupRequest { name: Some(name), ..Default::default() })
    }

    pub fn begin_rename(&mut self, group_id: &str) {
        if let Some(group) = self.group(group_id) {
            self.rename = Some(RenameDraft {
                group_id: group_id.to_string(),
                value: group.name.clone(),
                saving: false,
                error: None,
            });
        }
    }

    pub fn apply_renamed(&mut self, group: BotGroup) {
        self.upsert_group(group);
        self.rename = None;
    }

    pub fn request_delete(&mut self, group_id: &str) {
        if self.group(group_id).is_some() {
            self.delete_confirm_id = Some(group_id.to_string());
            self.deleting_group = false;
        }
    }

    pub fn cancel_delete(&mut self) {
        self.delete_confirm_id = None;
        self.deleting_group = false;
    }

    pub fn files_state(&self, group_id: &str) -> Option<&GroupFilesState> {
        self.files_states.get(group_id)
    }

    pub fn ensure_files_state(&mut self, group_id: &str) -> &mut GroupFilesState {
        self.files_states.entry(group_id.to_string()).or_default()
    }

    /// Toggle the Files & Charter drawer. Opening it closes the Members &
    /// Routing panel so the right column never stacks two panels.
    pub fn toggle_files_drawer(&mut self, group_id: &str) -> bool {
        let open = !self.ensure_files_state(group_id).open;
        self.ensure_files_state(group_id).open = open;
        if open { self.settings_open = false; }
        open
    }

    /// Toggle the Members & Routing panel. Opening it closes the Files &
    /// Charter drawer of the same group.
    pub fn toggle_settings_panel(&mut self, group_id: &str) -> bool {
        let open = !self.settings_open;
        self.settings_open = open;
        if open {
            if let Some(files) = self.files_states.get_mut(group_id) { files.open = false; }
        }
        open
    }

    /// Close whichever right-hand panel is open (scrim click or either Close button).
    pub fn close_right_panels(&mut self, group_id: &str) {
        self.settings_open = false;
        if let Some(files) = self.files_states.get_mut(group_id) { files.open = false; }
    }

    pub fn apply_charter_loaded(&mut self, group_id: &str, content: String) {
        let state = self.ensure_files_state(group_id);
        state.charter_original = content.clone();
        state.charter_draft = content;
        state.charter_loaded = true;
        state.charter_loading = false;
        state.charter_error = None;
        state.charter_saved_notice = false;
    }

    pub fn apply_charter_error(&mut self, group_id: &str, error: String, saving: bool) {
        let state = self.ensure_files_state(group_id);
        state.charter_loading = false;
        if saving {
            state.charter_saving = false;
        }
        state.charter_error = Some(error);
    }

    pub fn begin_charter_save(&mut self, group_id: &str) -> Result<String, String> {
        let state = self.ensure_files_state(group_id);
        if state.charter_saving {
            return Err("Already saving GROUP.md".to_string());
        }
        validate_group_md(&state.charter_draft)?;
        state.charter_saving = true;
        state.charter_error = None;
        state.charter_saved_notice = false;
        Ok(state.charter_draft.clone())
    }

    pub fn apply_charter_saved(&mut self, group_id: &str) {
        let state = self.ensure_files_state(group_id);
        state.charter_original = state.charter_draft.clone();
        state.charter_loaded = true;
        state.charter_saving = false;
        state.charter_saved_notice = true;
        state.charter_error = None;
    }

    pub fn apply_artifacts_dir(&mut self, group_id: &str, dir: String, entries: Vec<BotGroupArtifactEntry>) {
        let state = self.ensure_files_state(group_id);
        state.dir_entries.insert(dir, sort_group_artifact_entries(&entries));
        state.dir_loading = false;
        state.dir_error = None;
    }

    pub fn apply_artifacts_error(&mut self, group_id: &str, error: String, file_op: bool) {
        let state = self.ensure_files_state(group_id);
        if file_op {
            state.file_loading = false;
            state.file_saving = false;
            state.file_error = Some(error);
        } else {
            state.dir_loading = false;
            state.dir_error = Some(error);
        }
    }

    pub fn apply_artifact_file(&mut self, group_id: &str, rel_path: &str, data: BotGroupArtifactContent) {
        let state = self.ensure_files_state(group_id);
        if state.selected_path.as_deref() != Some(rel_path) {
            return;
        }
        state.file_draft = data.content.clone().unwrap_or_default();
        state.file_data = Some(data);
        state.file_loading = false;
        state.file_error = None;
        state.file_saved_notice = false;
    }

    pub fn apply_artifact_saved(&mut self, group_id: &str, rel_path: &str, content: String) {
        let state = self.ensure_files_state(group_id);
        if let Some(data) = state.file_data.as_mut() {
            data.content = Some(content.clone());
            data.size = content.len() as u64;
            data.binary = false;
            data.truncated = false;
        }
        state.file_draft = content;
        state.selected_path = Some(rel_path.to_string());
        state.file_saving = false;
        state.file_saved_notice = true;
        state.file_error = None;
    }

    pub fn apply_artifact_deleted(&mut self, group_id: &str, rel_path: &str) {
        let state = self.ensure_files_state(group_id);
        if state.selected_path.as_deref() == Some(rel_path) {
            state.selected_path = None;
            state.file_data = None;
            state.file_draft.clear();
        }
        if state.confirm_delete_path.as_deref() == Some(rel_path) {
            state.confirm_delete_path = None;
        }
        state.deleting = false;
        let dir = parent_artifact_dir(rel_path);
        if let Some(entries) = state.dir_entries.get_mut(&dir) {
            entries.retain(|e| e.rel_path != rel_path);
        }
    }

    pub fn set_error(&mut self, message: String) {
        self.status_error = Some(message);
    }

    pub fn clear_error(&mut self) {
        self.status_error = None;
    }

    pub fn set_notice(&mut self, message: String) {
        self.notice = Some(message);
    }

    pub fn selected_available_members(&self, group_id: &str) -> usize {
        self.available_bots_for_group(group_id).len()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{SendOutcome, StopOutcome};
    use mt_plugin_groups::groups::{
        group_member_session_id, BotGroupArtifactEntry, BotGroupMember, BotGroupMessageAuthor,
    };

    fn bot(id: &str, name: &str, status: BotStatus) -> BotRecord {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": name,
            "folder": id,
            "homePath": format!("C:/data/bots/{id}"),
            "role": "Helper",
            "avatar": name.chars().take(2).collect::<String>().to_uppercase(),
            "accentColor": "blue",
            "status": match status { BotStatus::Active => "active", BotStatus::Paused => "paused" },
            "agent": "pi",
            "permission": "acceptEdits",
            "sessions": [],
            "linkedProjects": [],
            "createdAt": 1000u64,
            "updatedAt": 1000u64
        }))
        .unwrap()
    }

    fn group(id: &str, name: &str, member_ids: &[&str]) -> BotGroup {
        BotGroup {
            id: id.to_string(),
            name: name.to_string(),
            home_path: format!("C:/data/bots/groups/{id}"),
            reply_mode: BotGroupReplyMode::All,
            default_bot_id: member_ids.first().map(|s| s.to_string()),
            members: member_ids
                .iter()
                .enumerate()
                .map(|(i, bot_id)| BotGroupMember {
                    bot_id: bot_id.to_string(),
                    session_id: group_member_session_id(id, bot_id),
                    joined_at: 1000 + i as u64,
                    last_seen_sequence: 0,
                    extra: serde_json::Map::new(),
                })
                .collect(),
            revision: 3,
            last_sequence: 0,
            stopped_through_sequence: 0,
            allow_peer_mentions: false,
            created_at: 1000,
            updated_at: 1000,
            extra: serde_json::Map::new(),
        }
    }

    fn message(id: &str, sequence: u64, author: BotGroupMessageAuthor, text: &str) -> BotGroupMessage {
        BotGroupMessage {
            id: id.to_string(),
            client_message_id: None,
            sequence,
            author,
            bot_id: None,
            bot_name: None,
            text: text.to_string(),
            hop_count: 0,
            created_at: sequence * 1000,
            extra: serde_json::Map::new(),
        }
    }

    fn turn(op: &str, group_id: &str, bot_id: &str, sequence: u64, state: BotGroupTurnState) -> BotGroupTurn {
        BotGroupTurn {
            operation_id: op.to_string(),
            group_id: group_id.to_string(),
            bot_id: bot_id.to_string(),
            session_id: group_member_session_id(group_id, bot_id),
            sequence,
            revision: 1,
            hop_count: 0,
            state,
            created_at: sequence * 1000,
            updated_at: sequence * 1000,
        }
    }

    fn seeded_state() -> GroupsUiState {
        let mut state = GroupsUiState::new(BackendMode::StoreOnly);
        state.apply_snapshot(
            vec![group("g1", "Alpha Squad", &["bot-a", "bot-b"]), group("g2", "Empty Room", &[])],
            vec![
                bot("bot-a", "Alpha", BotStatus::Active),
                bot("bot-b", "Beta", BotStatus::Paused),
                bot("bot-c", "Gamma", BotStatus::Active),
            ],
        );
        state
    }

    fn page(group_id: &str, revision: u64, messages: Vec<BotGroupMessage>, turns: Vec<BotGroupTurn>, total: usize, has_more: bool, next: Option<u64>) -> MessagesPage {
        let active = turns.iter().filter(|t| is_turn_active(t.state)).cloned().collect();
        MessagesPage {
            group_id: group_id.to_string(),
            revision,
            messages,
            total,
            has_more,
            next_before_sequence: next,
            skipped_corrupt_lines: 0,
            turns,
            active_turns: active,
        }
    }

    #[test]
    fn snapshot_selection_and_member_available_helpers() {
        let mut state = seeded_state();
        assert_eq!(state.selected_group_id.as_deref(), Some("g1"));
        assert_eq!(state.member_metas("g1").len(), 2);
        assert_eq!(state.member_metas("g1")[1].status, BotStatus::Paused);
        let available: Vec<&str> = state
            .available_bots_for_group("g1")
            .iter()
            .map(|b| b.id.as_str())
            .collect();
        assert_eq!(available, vec!["bot-c"]);
        assert_eq!(state.bot_display_name("bot-c"), "Gamma");
        assert_eq!(state.bot_display_name("bot-missing"), "bot-missing");
        state.select_group("g2");
        assert_eq!(state.selected_group_id.as_deref(), Some("g2"));
        // Selecting a missing group is ignored.
        state.select_group("nope");
        assert_eq!(state.selected_group_id.as_deref(), Some("g2"));
        // Removing the selected group selects the first remaining one.
        state.remove_group("g2");
        assert_eq!(state.selected_group_id.as_deref(), Some("g1"));
    }

    #[test]
    fn new_group_draft_toggles_members_defaults_and_validates() {
        let mut draft = NewGroupDraft::default();
        assert!(draft.build_request().is_err());
        draft.name = "  Release Crew ".into();
        draft.toggle_member("bot-a");
        assert_eq!(draft.default_bot_id.as_deref(), Some("bot-a"));
        draft.toggle_member("bot-b");
        assert_eq!(draft.selected_member_ids, vec!["bot-a", "bot-b"]);
        draft.reply_mode = BotGroupReplyMode::Mentions;
        draft.allow_peer_mentions = true;
        let req = draft.build_request().unwrap();
        assert_eq!(req.name, "Release Crew");
        assert_eq!(req.member_bot_ids, vec!["bot-a", "bot-b"]);
        assert_eq!(req.default_bot_id.as_deref(), Some("bot-a"));
        assert_eq!(req.reply_mode, Some(BotGroupReplyMode::Mentions));
        assert_eq!(req.allow_peer_mentions, Some(true));

        // Unselecting the default moves it to the next selected member.
        draft.toggle_member("bot-a");
        assert_eq!(draft.default_bot_id.as_deref(), Some("bot-b"));
        draft.toggle_member("bot-b");
        assert!(draft.default_bot_id.is_none());
        assert!(draft.build_request().is_err());

        draft.name = "  ".into();
        draft.toggle_member("bot-a");
        assert_eq!(
            draft.build_request().unwrap_err(),
            "Please enter a name for this group."
        );

        draft.name = "Room".into();
        draft.default_bot_id = Some("bot-z".into());
        draft.ensure_default_in_members();
        assert_eq!(draft.default_bot_id.as_deref(), Some("bot-a"));
        draft.reset();
        assert!(!draft.open);
        assert!(draft.selected_member_ids.is_empty());
    }

    #[test]
    fn latest_page_first_load_merges_messages_and_respects_has_more() {
        let mut state = seeded_state();
        let state_g1 = state.ensure_chat_state("g1");
        state_g1.loading = true;
        state.apply_latest_page(page(
            "g1",
            7,
            vec![
                message("m3", 3, BotGroupMessageAuthor::Bot, "reply B"),
                message("m2", 2, BotGroupMessageAuthor::Owner, "question"),
            ],
            vec![turn("t1", "g1", "bot-a", 2, BotGroupTurnState::Running)],
            5,
            true,
            Some(2),
        ));
        let chat = state.chat_state("g1").unwrap();
        assert_eq!(chat.revision, 7);
        assert_eq!(state.group("g1").unwrap().revision, 7);
        assert_eq!(chat.messages.len(), 2);
        assert_eq!(chat.messages[0].sequence, 2);
        assert_eq!(chat.total, 5);
        assert!(chat.has_more);
        assert_eq!(chat.next_before_sequence, Some(2));
        assert!(chat.loaded_once);
        assert!(!chat.loading);
        assert_eq!(chat.turns.len(), 1);
        assert!(state.has_active_turns("g1"));

        // Second latest page merges by id (incoming wins) and clears has_more once total reached.
        let mut updated = message("m2", 2, BotGroupMessageAuthor::Owner, "question edited");
        updated.created_at = 2000;
        state.apply_latest_page(page(
            "g1",
            7,
            vec![
                message("m4", 4, BotGroupMessageAuthor::Owner, "next"),
                message("m3", 3, BotGroupMessageAuthor::Bot, "reply B"),
                updated,
            ],
            vec![turn("t1", "g1", "bot-a", 2, BotGroupTurnState::Completed)],
            4,
            false,
            Some(1),
        ));
        let chat = state.chat_state("g1").unwrap();
        let seqs: Vec<u64> = chat.messages.iter().map(|m| m.sequence).collect();
        assert_eq!(seqs, vec![2, 3, 4]);
        assert_eq!(chat.messages[0].text, "question edited");
        assert!(chat.has_more, "3 loaded messages of 4 still has older page");
        assert_eq!(chat.next_before_sequence, Some(2));
        assert_eq!(chat.turns[0].state, BotGroupTurnState::Completed);
        assert!(!state.has_active_turns("g1"));
        // Loading the remaining older page clears has_more.
        state.apply_older_page(
            "g1",
            page(
                "g1",
                7,
                vec![message("m1", 1, BotGroupMessageAuthor::Owner, "first")],
                Vec::new(),
                4,
                false,
                None,
            ),
        );
        let chat = state.chat_state("g1").unwrap();
        assert_eq!(chat.messages.len(), 4);
        assert!(!chat.has_more);
        assert_eq!(chat.messages[0].sequence, 1);
    }

    #[test]
    fn older_page_merges_and_updates_cursor_and_errors_reset_flags() {
        let mut state = seeded_state();
        state.apply_latest_page(page(
            "g1",
            1,
            vec![message("m3", 3, BotGroupMessageAuthor::Owner, "third")],
            vec![turn("t1", "g1", "bot-a", 3, BotGroupTurnState::Queued)],
            3,
            true,
            Some(2),
        ));
        state.ensure_chat_state("g1").loading_older = true;
        state.apply_older_page(
            "g1",
            page(
                "g1",
                1,
                vec![
                    message("m2", 2, BotGroupMessageAuthor::Owner, "second"),
                    message("m1", 1, BotGroupMessageAuthor::Owner, "first"),
                ],
                Vec::new(),
                3,
                false,
                None,
            ),
        );
        let chat = state.chat_state("g1").unwrap();
        let seqs: Vec<u64> = chat.messages.iter().map(|m| m.sequence).collect();
        assert_eq!(seqs, vec![1, 2, 3]);
        assert!(!chat.has_more);
        assert_eq!(chat.next_before_sequence, None);
        assert!(!chat.loading_older);
        assert_eq!(chat.turns.len(), 1, "empty page turns keep existing turns");

        state.ensure_chat_state("g1").loading = true;
        state.ensure_chat_state("g1").loading_older = true;
        state.apply_page_error("g1", "boom".into(), false);
        let chat = state.chat_state("g1").unwrap();
        assert!(!chat.loading);
        assert_eq!(chat.error.as_deref(), Some("boom"));
        state.ensure_chat_state("g1").loading_older = true;
        state.apply_page_error("g1", "older boom".into(), true);
        assert!(!state.chat_state("g1").unwrap().loading_older);
    }

    #[test]
    fn composer_begin_send_validates_reuses_client_id_and_applies_outcome() {
        let mut state = seeded_state();
        assert_eq!(state.send_disabled_reason("g1"), Some("Type a message to send."));
        state.set_draft("g1", "   ".into(), 3);
        assert!(!state.composer_can_send("g1"));
        assert!(state.begin_send("g1").is_err());

        state.set_draft("g1", "  Hello @Gamma  ".into(), 17);
        assert!(state.composer_can_send("g1"));
        assert_eq!(state.send_disabled_reason("g1"), None);
        let (text, cid, rev) = state.begin_send("g1").unwrap();
        assert_eq!(text, "Hello @Gamma");
        assert_eq!(rev, 3);
        assert!(state.begin_send("g1").is_err(), "already sending");
        assert!(!state.composer_can_send("g1"));
        assert_eq!(state.send_disabled_reason("g1"), Some("Sending…"));

        // Failed send keeps the draft and reuses the idempotency key.
        state.apply_send_error("g1", "network down".into());
        assert!(state.draft("g1").contains("Hello"));
        assert!(state.status_error.as_deref().unwrap().contains("network down"));
        let (_, retry_cid, _) = state.begin_send("g1").unwrap();
        assert_eq!(retry_cid, cid, "retry must reuse client_message_id");

        // Store-only outcome: message merged, turn failed, explicit error state.
        state.apply_send_outcome(SendOutcome {
            group_id: "g1".into(),
            revision: 3,
            message: message("m1", 1, BotGroupMessageAuthor::Owner, "Hello @Gamma"),
            turns: vec![turn("t1", "g1", "bot-a", 1, BotGroupTurnState::Failed)],
            deduplicated: false,
            dispatched: false,
        });
        let chat = state.chat_state("g1").unwrap();
        assert_eq!(chat.messages.len(), 1);
        assert_eq!(chat.turns[0].state, BotGroupTurnState::Failed);
        assert!(!chat.sending);
        assert!(chat.error.as_deref().unwrap().contains("dispatch backend"));
        assert_eq!(state.draft("g1"), "");
        assert_eq!(state.group("g1").unwrap().last_sequence, 1);
        assert!(!state.pending_client_ids.contains_key("g1"));

        // Dispatch outcome with no error and appended turn.
        state.set_draft("g1", "Second".into(), 6);
        let _ = state.begin_send("g1").unwrap();
        state.apply_send_outcome(SendOutcome {
            group_id: "g1".into(),
            revision: 3,
            message: message("m2", 2, BotGroupMessageAuthor::Owner, "Second"),
            turns: vec![turn("t2", "g1", "bot-a", 2, BotGroupTurnState::Queued)],
            deduplicated: false,
            dispatched: true,
        });
        let chat = state.chat_state("g1").unwrap();
        assert_eq!(chat.messages.len(), 2);
        assert!(chat.error.is_none());
        assert_eq!(chat.turns.len(), 2);
        assert!(state.has_active_turns("g1"));
        assert_eq!(state.draft("g1"), "");
    }

    #[test]
    fn stop_outcome_marks_active_turns_stopped_and_bumps_group_revision() {
        let mut state = seeded_state();
        state.apply_latest_page(page(
            "g1",
            3,
            vec![message("m1", 1, BotGroupMessageAuthor::Owner, "go")],
            vec![
                turn("t1", "g1", "bot-a", 1, BotGroupTurnState::Running),
                turn("t2", "g1", "bot-b", 1, BotGroupTurnState::Queued),
                turn("t0", "g1", "bot-a", 1, BotGroupTurnState::Completed),
            ],
            1,
            false,
            None,
        ));
        state.ensure_chat_state("g1").stopping = true;
        state.apply_stop_outcome(StopOutcome {
            group_id: "g1".into(),
            new_revision: 4,
            stopped_through_sequence: 1,
            running_session_ids_to_abort: vec![],
            stopped_queued_count: 1,
            stopped_running_count: 1,
        });
        let chat = state.chat_state("g1").unwrap();
        assert!(!chat.stopping);
        assert_eq!(chat.revision, 4);
        assert_eq!(chat.turns[0].state, BotGroupTurnState::Stopped);
        assert_eq!(chat.turns[1].state, BotGroupTurnState::Stopped);
        assert_eq!(chat.turns[2].state, BotGroupTurnState::Completed);
        let g = state.group("g1").unwrap();
        assert_eq!(g.revision, 4);
        assert_eq!(g.stopped_through_sequence, 1);
        assert!(state.notice.as_deref().unwrap().contains("Stopped 1 running"));

        state.ensure_chat_state("g1").stopping = true;
        state.apply_stop_error("g1", "nope".into());
        assert!(!state.chat_state("g1").unwrap().stopping);
        assert!(state.status_error.as_deref().unwrap().contains("nope"));
    }

    #[test]
    fn sidebar_rows_report_dot_states_counts_and_activity() {
        let mut state = seeded_state();
        // g1: bot-a active, bot-b paused -> Active with 1 active member.
        let rows = state.sidebar_rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].dot_state, GroupDotState::Active);
        assert_eq!(rows[0].active_member_count, 1);
        assert_eq!(rows[0].member_count, 2);
        assert!(rows[0].is_active);
        assert_eq!(rows[1].dot_state, GroupDotState::Paused);
        assert_eq!(rows[1].activity, "No members");

        // Running activity takes precedence.
        state.apply_latest_page(page(
            "g1",
            3,
            vec![message("m1", 1, BotGroupMessageAuthor::Owner, "go")],
            vec![
                turn("t1", "g1", "bot-a", 1, BotGroupTurnState::Running),
                turn("t2", "g1", "bot-b", 1, BotGroupTurnState::Queued),
            ],
            1,
            false,
            None,
        ));
        let row = &state.sidebar_rows()[0];
        assert_eq!(row.dot_state, GroupDotState::Running);
        assert_eq!(row.activity, "1 replying, 1 queued…");

        // Fully stopped group shows Stopped.
        state.groups[0].last_sequence = 1;
        state.apply_stop_outcome(StopOutcome {
            group_id: "g1".into(),
            new_revision: 4,
            stopped_through_sequence: 1,
            running_session_ids_to_abort: vec![],
            stopped_queued_count: 1,
            stopped_running_count: 1,
        });
        let row = &state.sidebar_rows()[0];
        assert_eq!(row.dot_state, GroupDotState::Stopped);
        assert_eq!(row.activity, "Stopped");
        assert_eq!(GroupDotState::Running.label(), "Replying");
    }

    #[test]
    fn standalone_groups_sidebar_rows_match_old_sidebar_copy() {
        let bots = vec![
            bot("bot-a", "Alpha", BotStatus::Active),
            bot("bot-b", "Beta", BotStatus::Paused),
        ];
        let mut g = group("g1", "Alpha Squad", &["bot-a", "bot-b"]);
        g.reply_mode = BotGroupReplyMode::Mentions;
        let mut running = HashSet::new();
        let rows = sidebar_rows_for(
            std::slice::from_ref(&g),
            &bots,
            Some("g1"),
            &running,
        );
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert!(row.is_active);
        assert_eq!(row.subtitle(), "2 members · Mentions");
        assert_eq!(row.row_title(), "Alpha Squad (2 members)");
        assert_eq!(row.dot_state, GroupDotState::Active);
        assert_eq!(row.dot_title(), "1 active member");

        running.insert("g1".to_string());
        let row = sidebar_rows_for(
            std::slice::from_ref(&g),
            &bots,
            None,
            &running,
        )
        .remove(0);
        assert_eq!(row.dot_state, GroupDotState::Running);
        assert_eq!(row.dot_title(), "Replying");

        running.clear();
        g.last_sequence = 3;
        g.stopped_through_sequence = 3;
        let row = sidebar_rows_for(std::slice::from_ref(&g), &bots, None, &running).remove(0);
        assert_eq!(row.dot_state, GroupDotState::Stopped);
        assert_eq!(row.dot_title(), "Stopped");

        let single = group("g2", "Solo", &["bot-b"]);
        let row = sidebar_rows_for(&[single], &bots, None, &running).remove(0);
        assert_eq!(row.subtitle(), "1 member · All");
        assert_eq!(row.dot_state, GroupDotState::Paused);
        assert_eq!(row.dot_title(), "No active members");
    }

    #[test]
    fn mention_picker_updates_navigates_accepts_and_closes() {
        let mut state = seeded_state();
        state.set_draft("g1", "hello @Al".into(), 9);
        assert!(state.mention.is_open());
        assert_eq!(state.mention.candidates.len(), 1);
        assert_eq!(state.mention.candidates[0].bot_id, "bot-a");
        let res = state.accept_mention("g1").unwrap();
        assert_eq!(res.text, "hello @Alpha ");
        assert_eq!(res.cursor_pos, 13);
        assert_eq!(state.draft("g1"), "hello @Alpha ");
        assert!(!state.mention.is_open());

        // Query matching both members (empty after @) navigates with wrap-around.
        state.set_draft("g1", "@".into(), 1);
        assert_eq!(state.mention.candidates.len(), 2);
        assert_eq!(state.mention.candidates[0].bot_id, "bot-a");
        assert_eq!(state.mention.candidates[1].bot_id, "bot-b");
        state.move_mention_selection(1);
        assert_eq!(state.mention.selected_idx, 1);
        state.move_mention_selection(1);
        assert_eq!(state.mention.selected_idx, 0);
        state.move_mention_selection(-1);
        assert_eq!(state.mention.selected_idx, 1);
        let res = state.accept_mention("g1").unwrap();
        assert_eq!(res.text, "@Beta ");

        // Email-like input and trailing space close the picker.
        state.set_draft("g1", "foo@bar".into(), 7);
        assert!(!state.mention.is_open());
        state.set_draft("g1", "hello @Al".into(), 9);
        state.set_draft("g1", "hello @Al ".into(), 10);
        assert!(!state.mention.is_open());
        // Empty draft clears mention and stored draft.
        state.set_draft("g1", "".into(), 0);
        assert_eq!(state.draft("g1"), "");
        assert!(!state.draft_preview("g1").is_none());
    }

    #[test]
    fn draft_preview_uses_reply_mode_mentions_and_last_responder() {
        let mut state = seeded_state();
        // g1 is All mode: active Alpha only (Beta is paused).
        state.set_draft("g1", "Status?".into(), 7);
        let preview = state.draft_preview("g1").unwrap();
        assert_eq!(preview.responders.len(), 1);
        assert_eq!(preview.responders[0].bot_id, "bot-a");
        assert_eq!(preview.summary, "Will reply: Alpha (1 paused skipped)");

        // Mentions mode routes only mentioned bots.
        state.groups[0].reply_mode = BotGroupReplyMode::Mentions;
        state.set_draft("g1", "Ping @Beta".into(), 10);
        let preview = state.draft_preview("g1").unwrap();
        assert!(preview.responders.is_empty());
        assert_eq!(preview.summary, "Mentioned bot is paused: Beta");

        // Bot mode falls back to last responder from stored bot messages.
        state.groups[0].reply_mode = BotGroupReplyMode::Bot;
        state.groups[0].default_bot_id = None;
        let mut reply = message("m1", 1, BotGroupMessageAuthor::Bot, "hi");
        reply.bot_id = Some("bot-b".into());
        // Beta is paused so the fallback skips it to first active (Alpha).
        state.apply_latest_page(page("g1", 3, vec![reply], vec![], 1, false, None));
        assert_eq!(state.last_responder_bot_id("g1").as_deref(), Some("bot-b"));
        let preview = state.draft_preview("g1").unwrap();
        assert_eq!(preview.responders[0].bot_id, "bot-a");
    }

    #[test]
    fn settings_patch_builders_match_ts_behavior() {
        let mut state = seeded_state();
        // Switching to Bot picks existing default (bot-a).
        let patch = state.quick_switch_request("g1", BotGroupReplyMode::Bot).unwrap();
        assert_eq!(patch.name, None);
        assert_eq!(patch.reply_mode, Some(BotGroupReplyMode::Bot));
        assert_eq!(patch.default_bot_id, Some(Some("bot-a".into())));

        // Without an explicit default, switching to Bot picks the first member.
        state.groups[0].default_bot_id = None;
        let patch = state.quick_switch_request("g1", BotGroupReplyMode::Bot).unwrap();
        assert_eq!(patch.default_bot_id, Some(Some("bot-a".into())));

        // Switching to All/Mentions leaves default untouched.
        let patch = state.quick_switch_request("g1", BotGroupReplyMode::All).unwrap();
        assert_eq!(patch.default_bot_id, None);
        assert_eq!(patch.reply_mode, Some(BotGroupReplyMode::All));

        let patch = state.peer_toggle_request("g1").unwrap();
        assert_eq!(patch.allow_peer_mentions, Some(true));
        state.groups[0].allow_peer_mentions = true;
        assert_eq!(state.peer_toggle_request("g1").unwrap().allow_peer_mentions, Some(false));

        let patch = state.default_bot_request(Some("bot-b".into()));
        assert_eq!(patch.default_bot_id, Some(Some("bot-b".into())));
        let cleared = state.default_bot_request(None);
        assert_eq!(cleared.default_bot_id, Some(None));

        // Rename validates and updates on apply.
        assert_eq!(
            state.rename_request("g1", "  ").unwrap_err(),
            "Please enter a name for this group."
        );
        let patch = state.rename_request("g1", "  New Name ").unwrap();
        assert_eq!(patch.name.as_deref(), Some("New Name"));
        state.begin_rename("g1");
        assert_eq!(state.rename.as_ref().unwrap().value, "Alpha Squad");
        let mut renamed = state.group("g1").unwrap().clone();
        renamed.name = "New Name".into();
        state.apply_renamed(renamed);
        assert!(state.rename.is_none());
        assert_eq!(state.group("g1").unwrap().name, "New Name");

        assert!(state.rename_request("missing", "x").is_err());
        assert!(state.quick_switch_request("missing", BotGroupReplyMode::All).is_none());
    }

    #[test]
    fn delete_confirm_transitions_and_cleanup() {
        let mut state = seeded_state();
        state.select_group("g2");
        state.request_delete("g2");
        assert_eq!(state.delete_confirm_id.as_deref(), Some("g2"));
        state.cancel_delete();
        assert!(state.delete_confirm_id.is_none());
        state.request_delete("does-not-exist");
        assert!(state.delete_confirm_id.is_none());

        state.request_delete("g2");
        state.deleting_group = true;
        state.remove_group("g2");
        assert!(state.delete_confirm_id.is_none());
        assert_eq!(state.selected_group_id.as_deref(), Some("g1"));
        assert!(state.group("g2").is_none());
    }

    #[test]
    fn charter_drawer_load_edit_dirty_save_and_validation() {
        let mut state = seeded_state();
        assert!(state.toggle_files_drawer("g1"));
        assert!(state.files_state("g1").unwrap().open);
        state.apply_charter_loaded("g1", "# Charter\nBe nice.\n".into());
        {
            let files = state.files_state("g1").unwrap();
            assert!(files.charter_loaded);
            assert!(!files.charter_dirty());
        }
        state.ensure_files_state("g1").charter_draft = "# Charter\nShip tests.\n".into();
        assert!(state.files_state("g1").unwrap().charter_dirty());
        let content = state.begin_charter_save("g1").unwrap();
        assert_eq!(content, "# Charter\nShip tests.\n");
        assert!(state.begin_charter_save("g1").is_err(), "already saving");
        state.apply_charter_saved("g1");
        let files = state.files_state("g1").unwrap();
        assert!(!files.charter_dirty());
        assert!(files.charter_saved_notice);
        assert!(!files.charter_saving);
        assert_eq!(files.charter_original, "# Charter\nShip tests.\n");

        // Oversized GROUP.md is rejected before touching the backend.
        state.ensure_files_state("g1").charter_draft =
            "x".repeat(mt_plugin_groups::groups::MAX_GROUP_MD_BYTES + 1);
        assert!(state.begin_charter_save("g1").unwrap_err().contains("too large"));

        state.apply_charter_error("g1", "disk full".into(), true);
        let files = state.files_state("g1").unwrap();
        assert!(!files.charter_saving);
        assert_eq!(files.charter_error.as_deref(), Some("disk full"));
        assert!(!state.toggle_files_drawer("g1"));
    }

    #[test]
    fn right_panels_are_mutually_exclusive_and_close_together() {
        let mut state = seeded_state();
        assert!(!state.settings_open);

        // Opening Files & Charter leaves Settings closed.
        assert!(state.toggle_files_drawer("g1"));
        assert!(state.files_state("g1").unwrap().open);
        assert!(!state.settings_open);

        // Opening Settings closes the Files drawer of the same group.
        assert!(state.toggle_settings_panel("g1"));
        assert!(state.settings_open);
        assert!(!state.files_state("g1").unwrap().open);

        // Opening Files again closes Settings.
        assert!(state.toggle_files_drawer("g1"));
        assert!(!state.settings_open);
        assert!(state.files_state("g1").unwrap().open);

        // Closing the open panel leaves the other one closed too.
        state.close_right_panels("g1");
        assert!(!state.settings_open);
        assert!(!state.files_state("g1").unwrap().open);

        // Toggling Settings never creates a Files drawer for a group that has none.
        assert!(state.toggle_settings_panel("g2"));
        assert!(state.files_state("g2").is_none());
        assert!(!state.toggle_settings_panel("g2"));
        assert!(!state.settings_open);
    }

    #[test]
    fn artifacts_drawer_sorts_entries_and_handles_file_read_save_delete() {
        let mut state = seeded_state();
        let entry = |name: &str, is_dir: bool, size: u64| BotGroupArtifactEntry {
            name: name.into(),
            rel_path: name.into(),
            is_dir,
            size,
            modified_at: None,
        };
        state.ensure_files_state("g1").dir_loading = true;
        state.apply_artifacts_dir(
            "g1",
            String::new(),
            vec![
                entry("zebra.md", false, 120),
                entry("reports", true, 0),
                entry("alpha.md", false, 64),
            ],
        );
        let files = state.files_state("g1").unwrap();
        let names: Vec<&str> = files.dir_entries[""]
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, vec!["reports", "alpha.md", "zebra.md"]);
        assert!(!files.dir_loading);

        // Open a markdown artifact.
        state.ensure_files_state("g1").selected_path = Some("alpha.md".into());
        state.ensure_files_state("g1").file_loading = true;
        state.apply_artifact_file(
            "g1",
            "alpha.md",
            BotGroupArtifactContent {
                rel_path: "alpha.md".into(),
                content: Some("hello".into()),
                binary: false,
                size: 5,
                truncated: false,
            },
        );
        assert_eq!(state.files_state("g1").unwrap().file_draft, "hello");
        assert!(!state.files_state("g1").unwrap().artifact_dirty());
        state.ensure_files_state("g1").file_draft = "hello world".into();
        assert!(state.files_state("g1").unwrap().artifact_dirty());
        state.ensure_files_state("g1").file_saving = true;
        state.apply_artifact_saved("g1", "alpha.md", "hello world".into());
        let files = state.files_state("g1").unwrap();
        assert!(!files.file_saving);
        assert!(files.file_saved_notice);
        assert_eq!(files.file_data.as_ref().unwrap().size, 11);

        // Stale read responses for another path are ignored.
        state.ensure_files_state("g1").selected_path = Some("zebra.md".into());
        state.apply_artifact_file(
            "g1",
            "alpha.md",
            BotGroupArtifactContent {
                rel_path: "alpha.md".into(),
                content: Some("stale".into()),
                binary: false,
                size: 5,
                truncated: false,
            },
        );
        assert!(state.files_state("g1").unwrap().file_data.as_ref().unwrap().content.as_deref() == Some("hello world"));

        // Delete removes entry from cached dir and clears selection.
        state.apply_artifacts_dir("g1", String::new(), vec![entry("alpha.md", false, 11)]);
        state.ensure_files_state("g1").selected_path = Some("alpha.md".into());
        state.apply_artifact_deleted("g1", "alpha.md");
        let files = state.files_state("g1").unwrap();
        assert!(files.selected_path.is_none());
        assert!(files.dir_entries[""].is_empty());

        state.apply_artifacts_error("g1", "io".into(), false);
        assert_eq!(state.files_state("g1").unwrap().dir_error.as_deref(), Some("io"));
        state.apply_artifacts_error("g1", "file io".into(), true);
        let files = state.files_state("g1").unwrap();
        assert_eq!(files.file_error.as_deref(), Some("file io"));
        assert!(!files.file_loading);
    }
}

#[cfg(test)]
mod groups_parity_state_tests {
    use super::*;
    use mt_plugin_groups::groups::{BotGroupReplyMode, BotGroup};

    fn bot(id: &str, name: &str, avatar: &str) -> BotRecord {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": name,
            "folder": id,
            "homePath": "C:/tmp",
            "avatar": avatar,
            "accentColor": "blue",
            "status": "active",
            "agent": "pi",
            "permission": "acceptEdits",
            "sessions": [],
            "linkedProjects": [],
            "createdAt": 1,
            "updatedAt": 1
        }))
        .unwrap()
    }

    #[test]
    fn new_group_default_bot_tracks_selection() {
        let mut draft = NewGroupDraft::default();
        assert!(draft.default_bot_id.is_none());
        draft.toggle_member("b1");
        assert_eq!(draft.default_bot_id.as_deref(), Some("b1"));
        draft.toggle_member("b2");
        assert_eq!(draft.default_bot_id.as_deref(), Some("b1"));
        draft.default_bot_id = Some("b2".into());
        draft.toggle_member("b2");
        assert_eq!(draft.default_bot_id.as_deref(), Some("b1"));
        draft.toggle_member("b1");
        assert!(draft.default_bot_id.is_none());
        draft.toggle_member("b2");
        draft.default_bot_id = Some("ghost".into());
        draft.ensure_default_in_members();
        assert_eq!(draft.default_bot_id.as_deref(), Some("b2"));
    }

    #[test]
    fn new_group_request_defaults_to_first_member_and_validates() {
        let mut draft = NewGroupDraft {
            name: "Release Room".into(),
            ..NewGroupDraft::default()
        };
        assert!(draft.build_request().is_err());
        draft.toggle_member("b1");
        draft.toggle_member("b2");
        draft.default_bot_id = None;
        let req = draft.build_request().unwrap();
        assert_eq!(req.default_bot_id.as_deref(), Some("b1"));
        assert_eq!(req.member_bot_ids, vec!["b1", "b2"]);
        assert_eq!(req.reply_mode, Some(BotGroupReplyMode::Bot));
        draft.default_bot_id = Some("b2".into());
        assert_eq!(draft.build_request().unwrap().default_bot_id.as_deref(), Some("b2"));
        draft.toggle_member("b2");
        let req = draft.build_request().unwrap();
        assert_eq!(req.default_bot_id.as_deref(), Some("b1"));
        assert_eq!(req.member_bot_ids, vec!["b1"]);
    }

    #[test]
    fn accept_mention_inserts_quoted_name_for_multiword_bot() {
        let mut state = GroupsUiState::new(BackendMode::StoreOnly);
        let bots = vec![bot("b1", "Code Reviewer", "CR"), bot("b2", "Alpha", "AL")];
        let group: BotGroup = serde_json::from_value(serde_json::json!({
            "id": "g1",
            "name": "Room",
            "homePath": "C:/tmp",
            "replyMode": "mentions",
            "members": [ { "botId": "b1", "sessionId": "s1", "joinedAt": 1 } ],
            "allowPeerMentions": false,
            "lastSequence": 0,
            "stoppedThroughSequence": 0,
            "createdAt": 1,
            "updatedAt": 1
        }))
        .unwrap();
        state.apply_snapshot(vec![group], bots);
        state.select_group("g1");
        state.set_draft("g1", "ask @\"Code R".to_string(), 12);
        assert!(state.mention.is_open());
        let result = state.accept_mention("g1").unwrap();
        assert_eq!(result.text, "ask @\"Code Reviewer\" ");
        assert_eq!(state.draft("g1"), result.text);
        assert!(!state.mention.is_open());
        let members = state.member_metas("g1");
        assert_eq!(
            crate::model::parse_group_mentions(&result.text, &members),
            vec!["b1".to_string()]
        );
    }

    #[test]
    fn member_metas_include_role_status_and_avatar() {
        let mut state = GroupsUiState::new(BackendMode::StoreOnly);
        let mut b = bot("b1", "Code Reviewer", "text:CR");
        b.role = "Reviewer".into();
        let group: BotGroup = serde_json::from_value(serde_json::json!({
            "id": "g1",
            "name": "Room",
            "homePath": "C:/tmp",
            "replyMode": "bot",
            "members": [ { "botId": "b1", "sessionId": "s1", "joinedAt": 1 } ],
            "allowPeerMentions": false,
            "lastSequence": 0,
            "stoppedThroughSequence": 0,
            "createdAt": 1,
            "updatedAt": 1
        }))
        .unwrap();
        state.apply_snapshot(vec![group], vec![b]);
        let metas = state.member_metas("g1");
        assert_eq!(metas[0].name, "Code Reviewer");
        assert_eq!(metas[0].role, "Reviewer");
        assert_eq!(metas[0].avatar, "text:CR");
        assert!(!metas[0].paused());
    }
}

#[cfg(test)]
mod groups_parity_extra_state_tests {
    use super::*;

    #[test]
    fn default_bot_toggle_clears_error_and_reset_restores_defaults() {
        let mut draft = NewGroupDraft {
            open: true,
            name: "Room".into(),
            error: Some("bad".into()),
            ..Default::default()
        };
        draft.toggle_member("b1");
        assert!(draft.error.is_none());
        assert_eq!(draft.default_bot_id.as_deref(), Some("b1"));
        draft.reset();
        assert!(!draft.open);
        assert!(draft.name.is_empty());
        assert!(draft.selected_member_ids.is_empty());
        assert!(draft.default_bot_id.is_none());
    }


    #[test]
    fn regression_p1_5_upsert_group_bumps_revision_so_next_send_avoids_revision_conflict() {
        struct SilentRunner;
        impl mt_plugin_bots::scheduler::AutomationRunner for SilentRunner {
            fn execute(
                &self,
                req: mt_plugin_bots::scheduler::AutomationExecRequest,
            ) -> Result<mt_plugin_bots::scheduler::AutomationExecResult, String> {
                Ok(mt_plugin_bots::scheduler::AutomationExecResult {
                    reply_text: "ok".into(),
                    session_id: Some(req.run_session_id),
                    activity: Vec::new(),
                    has_transcript: false,
                })
            }
        }

        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-groups-rev-{}-{}",
            std::process::id(),
            mt_plugin_bots::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let bots_svc = mt_plugin_bots::BotsService::new_for_test(
            dir.clone(),
            std::sync::Arc::new(SilentRunner),
        );
        let b1 = bots_svc
            .create_bot(mt_plugin_bots::types::BotCreateInput {
                name: "Alpha".into(),
                ..Default::default()
            })
            .unwrap();
        let backend = crate::backend::GroupsBackend::with_bots_service(&dir, bots_svc);
        let group = backend
            .create_group(crate::backend::CreateGroupRequest {
                name: "Core".into(),
                member_bot_ids: vec![b1.id.clone()],
                default_bot_id: Some(b1.id.clone()),
                reply_mode: Some(BotGroupReplyMode::Bot),
                allow_peer_mentions: Some(false),
                group_md: None,
            })
            .unwrap();

        let mut state = GroupsUiState::new(BackendMode::Dispatch);
        state.apply_snapshot(vec![group.clone()], backend.list_bots());
        let page = backend.messages_page(&group.id, None, Some(40)).unwrap();
        let rev_before = page.revision;
        state.apply_latest_page(page);

        // Update group settings (bumps backend revision to rev_before + 1).
        let updated = backend
            .update_group(
                &group.id,
                crate::backend::UpdateGroupRequest {
                    allow_peer_mentions: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(updated.revision > rev_before);
        state.upsert_group(updated.clone());

        // Next send must resolve expected_revision == updated.revision (no RevisionConflict).
        state.set_draft(&group.id, "hello team".into(), 10);
        let (text, cid, expected_rev) = state.begin_send(&group.id).unwrap();
        assert_eq!(expected_rev, updated.revision);
        let sent = backend.send(&group.id, &text, Some(&cid), Some(expected_rev));
        assert!(
            sent.is_ok(),
            "expected send to succeed without RevisionConflict: {sent:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_p2_6_open_new_group_draft_preselects_first_two_bots_and_default() {
        let mut state = GroupsUiState::new(BackendMode::StoreOnly);
        let make_bot = |id: &str, name: &str| -> BotRecord {
            serde_json::from_value(serde_json::json!({
                "id": id,
                "name": name,
                "role": "Worker",
                "avatar": "BT",
                "accentColor": "blue",
                "agent": "pi",
                "status": "active",
                "homePath": format!("C:/tmp/{id}"),
                "createdAt": 1,
                "updatedAt": 1,
                "folder": id,
                "permission": "default"
            }))
            .unwrap()
        };
        state.apply_snapshot(
            vec![],
            vec![
                make_bot("bot_1", "Alpha"),
                make_bot("bot_2", "Beta"),
                make_bot("bot_3", "Gamma"),
            ],
        );
        state.open_new_group_draft();
        assert!(state.new_group.open);
        assert_eq!(
            state.new_group.selected_member_ids,
            vec!["bot_1".to_string(), "bot_2".to_string()]
        );
        assert_eq!(state.new_group.default_bot_id.as_deref(), Some("bot_1"));
    }
}


#[cfg(test)]
mod modal_escape_tests {
    use super::*;

    #[test]
    fn close_any_modal_closes_new_group_and_delete_in_order() {
        let mut state = GroupsUiState::new(BackendMode::StoreOnly);
        assert!(!state.close_any_modal());
        state.new_group.open = true;
        state.delete_confirm_id = Some("g1".into());
        assert!(state.close_any_modal());
        assert!(!state.new_group.open);
        assert_eq!(state.delete_confirm_id.as_deref(), Some("g1"));
        assert!(state.close_any_modal());
        assert!(state.delete_confirm_id.is_none());
        assert!(!state.close_any_modal());
    }
}
