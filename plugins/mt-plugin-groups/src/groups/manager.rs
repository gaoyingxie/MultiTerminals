use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use mt_host::json_store::LockedStore;
use mt_plugin_bots::now_ms;

use crate::clean_opt;

use super::paths::{ensure_path_inside_groups_root, validate_group_id};
use super::relay::{
    active_mentioned_members, build_group_delta_context, can_dispatch_turn, resolve_target_members,
};
use super::store::{read_all_group_messages_from, BotGroupStore};
use super::types::{
    group_member_session_id, BotGroup, BotGroupArtifactContent, BotGroupArtifactEntry,
    BotGroupMember, BotGroupMessage, BotGroupMessageAuthor, BotGroupTurn, BotGroupTurnState,
    BotGroupsFile, CreateBotGroupInput, GroupDeltaContext, GroupError, GroupMemberStatus,
    GroupTurnReservation, PeerMentionRelayInput, PeerMentionRelayResult, PeerRelaySkipReason,
    ReserveGroupTurnsInput, StopGroupResult, UpdateBotGroupInput,
};
use super::MAX_PEER_MENTION_HOPS;

pub struct GroupManager {
    store: BotGroupStore,
    persisted: LockedStore<BotGroupsFile>,
    pub(super) groups: Vec<BotGroup>,
    turns: Vec<BotGroupTurn>,
    pub(super) last_responder_by_group: HashMap<String, String>,
    idempotency_cache: HashMap<(String, String), GroupTurnReservation>,
}

impl GroupManager {
    pub fn open(data_dir: &Path) -> Self {
        Self::from_store(BotGroupStore::new(data_dir))
    }

    pub fn from_store(store: BotGroupStore) -> Self {
        let persisted = store.open_locked();
        let groups = persisted.read(|f| f.groups.clone());
        Self {
            store,
            persisted,
            groups,
            turns: Vec::new(),
            last_responder_by_group: HashMap::new(),
            idempotency_cache: HashMap::new(),
        }
    }

    pub fn store(&self) -> &BotGroupStore {
        &self.store
    }

    pub fn list_groups(&self) -> &[BotGroup] {
        &self.groups
    }

    pub fn get_group(&self, group_id: &str) -> Option<&BotGroup> {
        self.groups.iter().find(|g| g.id == group_id)
    }

    pub fn get_turn(&self, operation_id: &str) -> Option<&BotGroupTurn> {
        self.turns.iter().find(|t| t.operation_id == operation_id)
    }

    pub fn turns_for_group(&self, group_id: &str) -> Vec<BotGroupTurn> {
        self.turns.iter().filter(|t| t.group_id == group_id).cloned().collect()
    }

    fn require_group(&self, group_id: &str) -> Result<&BotGroup, GroupError> {
        self.get_group(group_id).ok_or_else(|| GroupError::NotFound(group_id.into()))
    }

    fn find_turn_idx(&self, operation_id: &str) -> Result<usize, GroupError> {
        self.turns
            .iter()
            .position(|t| t.operation_id == operation_id)
            .ok_or_else(|| GroupError::NotFound(format!("group turn '{operation_id}'")))
    }

    /// Mutate persisted groups atomically through [`LockedStore::mutate`], committing
    /// in-memory state only after the disk write succeeds.
    fn mutate_groups<R>(&mut self, f: impl FnOnce(&mut Vec<BotGroup>) -> Result<R, GroupError>) -> Result<R, GroupError> {
        let mut domain_err = None;
        let res = self.persisted.mutate(|file| match f(&mut file.groups) {
            Ok(v) => Ok(v),
            Err(err) => {
                domain_err = Some(err);
                Err(String::new())
            }
        });
        match res {
            Ok(val) => {
                self.groups = self.persisted.read(|f| f.groups.clone());
                Ok(val)
            }
            Err(io_msg) => Err(domain_err.unwrap_or(GroupError::Io(io_msg))),
        }
    }

    fn push_queued_turns(
        &mut self,
        group_id: &str,
        targets: Vec<(String, String)>,
        sequence: u64,
        revision: u64,
        hop_count: u8,
        now: u64,
    ) -> Vec<BotGroupTurn> {
        targets
            .into_iter()
            .map(|(bot_id, session_id)| {
                let turn = BotGroupTurn {
                    operation_id: mt_host::mint_id("gturn"),
                    group_id: group_id.into(),
                    bot_id,
                    session_id,
                    sequence,
                    revision,
                    hop_count,
                    state: BotGroupTurnState::Queued,
                    created_at: now,
                    updated_at: now,
                };
                self.turns.push(turn.clone());
                turn
            })
            .collect()
    }

    fn stop_matching_turns(
        &mut self,
        group_id: &str,
        target_bot_id: Option<&str>,
        now: u64,
    ) -> (Vec<String>, usize, usize) {
        let (mut abort_ids, mut stopped_queued, mut stopped_running) = (Vec::new(), 0, 0);
        for turn in &mut self.turns {
            if turn.group_id != group_id
                || target_bot_id.is_some_and(|tid| turn.bot_id != tid)
                || !turn.state.is_active()
            {
                continue;
            }
            if turn.state == BotGroupTurnState::Running {
                stopped_running += 1;
                if !abort_ids.contains(&turn.session_id) {
                    abort_ids.push(turn.session_id.clone());
                }
            } else {
                stopped_queued += 1;
            }
            turn.state = BotGroupTurnState::Stopped;
            turn.updated_at = now;
        }
        (abort_ids, stopped_queued, stopped_running)
    }

    fn find_idempotent_reservation(&mut self, group: &BotGroup, cid: &str) -> Result<Option<GroupTurnReservation>, GroupError> {
        let cache_key = (group.id.clone(), cid.to_string());
        if let Some(existing) = self.idempotency_cache.get(&cache_key) {
            let mut dedup = existing.clone();
            dedup.deduplicated = true;
            return Ok(Some(dedup));
        }
        let (persisted_msgs, _) = read_all_group_messages_from(Path::new(&group.home_path))?;
        let Some(existing_msg) = persisted_msgs
            .into_iter()
            .rev()
            .find(|m| m.client_message_id.as_deref() == Some(cid))
        else {
            return Ok(None);
        };
        let matching_turns = self
            .turns
            .iter()
            .filter(|t| t.group_id == group.id && t.sequence == existing_msg.sequence)
            .cloned()
            .collect();
        let res = GroupTurnReservation {
            group_id: group.id.clone(),
            revision: group.revision,
            message: existing_msg,
            turns: matching_turns,
            deduplicated: true,
        };
        self.idempotency_cache.insert(cache_key, res.clone());
        Ok(Some(res))
    }

    pub fn create_group(&mut self, input: CreateBotGroupInput) -> Result<BotGroup, GroupError> {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(GroupError::InvalidInput("group name cannot be empty".into()));
        }
        let group_id = mt_host::mint_id("grp");
        validate_group_id(&group_id)?;
        let now = now_ms();

        let mut seen = HashSet::new();
        let members: Vec<BotGroupMember> = input
            .member_bot_ids
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|id| !id.is_empty() && seen.insert(id.clone()))
            .map(|bot_id| BotGroupMember {
                session_id: group_member_session_id(&group_id, &bot_id),
                bot_id,
                joined_at: now,
                last_seen_sequence: 0,
                extra: serde_json::Map::new(),
            })
            .collect();

        let default_bot_id = clean_opt(input.default_bot_id);
        if let Some(ref default_id) = default_bot_id {
            if !members.iter().any(|m| &m.bot_id == default_id) {
                return Err(GroupError::InvalidInput(format!(
                    "default_bot_id '{default_id}' must be a member of the group"
                )));
            }
        }
        let home_dir = self.store.ensure_group_dir(&group_id, &name, input.group_md.as_deref())?;
        let group = BotGroup {
            id: group_id,
            name,
            home_path: home_dir.to_string_lossy().into_owned(),
            reply_mode: input.reply_mode,
            default_bot_id,
            members,
            revision: 1,
            last_sequence: 0,
            stopped_through_sequence: 0,
            allow_peer_mentions: input.allow_peer_mentions.unwrap_or(false),
            created_at: now,
            updated_at: now,
            extra: serde_json::Map::new(),
        };
        self.mutate_groups(|groups| {
            groups.push(group.clone());
            Ok(group)
        })
    }

    pub fn update_group(&mut self, group_id: &str, input: UpdateBotGroupInput) -> Result<BotGroup, GroupError> {
        let existing = self.require_group(group_id)?;
        if input.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
            return Err(GroupError::InvalidInput("group name cannot be empty".into()));
        }
        if let Some(Some(ref raw_default)) = input.default_bot_id {
            let trimmed = raw_default.trim();
            if !trimmed.is_empty() && !existing.members.iter().any(|m| m.bot_id == trimmed) {
                return Err(GroupError::InvalidInput(format!(
                    "default_bot_id '{trimmed}' must be a member of the group"
                )));
            }
        }
        if let Some(ref md) = input.group_md {
            self.store.write_group_md(group_id, md)?;
        }
        self.mutate_groups(|groups| {
            let group = find_group_mut(groups, group_id)?;
            if let Some(name) = input.name {
                group.name = name.trim().to_string();
            }
            if let Some(mode) = input.reply_mode {
                group.reply_mode = mode;
            }
            if let Some(default_patch) = input.default_bot_id {
                group.default_bot_id = clean_opt(default_patch);
            }
            if let Some(allow_peer) = input.allow_peer_mentions {
                group.allow_peer_mentions = allow_peer;
            }
            group.revision = group.revision.saturating_add(1);
            group.updated_at = now_ms();
            Ok(group.clone())
        })
    }

    pub fn delete_group(&mut self, group_id: &str, delete_files: bool) -> Result<(), GroupError> {
        let home_path = PathBuf::from(&self.require_group(group_id)?.home_path);
        if delete_files {
            let _ = ensure_path_inside_groups_root(&self.store.groups_root_dir(), &home_path)?;
        }
        self.mutate_groups(|groups| {
            let idx = groups.iter().position(|g| g.id == group_id).ok_or_else(|| GroupError::NotFound(group_id.into()))?;
            groups.remove(idx);
            Ok(())
        })?;
        self.turns.retain(|t| t.group_id != group_id);
        self.last_responder_by_group.remove(group_id);
        self.idempotency_cache.retain(|(gid, _), _| gid != group_id);
        if delete_files {
            self.store.remove_group_dir_safe(&home_path)?;
        }
        Ok(())
    }

    pub fn add_member(&mut self, group_id: &str, bot_id: &str) -> Result<BotGroup, GroupError> {
        let bot_id = bot_id.trim();
        if bot_id.is_empty() {
            return Err(GroupError::InvalidInput("bot_id cannot be empty".into()));
        }
        let now = now_ms();
        self.mutate_groups(|groups| {
            let group = find_group_mut(groups, group_id)?;
            if group.members.iter().any(|m| m.bot_id == bot_id) {
                return Err(GroupError::AlreadyMember { group_id: group_id.into(), bot_id: bot_id.into() });
            }
            group.members.push(BotGroupMember {
                bot_id: bot_id.into(),
                session_id: group_member_session_id(group_id, bot_id),
                joined_at: now,
                last_seen_sequence: 0,
                extra: serde_json::Map::new(),
            });
            group.revision = group.revision.saturating_add(1);
            group.updated_at = now;
            Ok(group.clone())
        })
    }

    pub fn remove_member(&mut self, group_id: &str, bot_id: &str) -> Result<(BotGroup, Vec<String>), GroupError> {
        let now = now_ms();
        let updated = self.mutate_groups(|groups| {
            let group = find_group_mut(groups, group_id)?;
            let pos = group
                .members
                .iter()
                .position(|m| m.bot_id == bot_id)
                .ok_or_else(|| GroupError::MemberNotFound { group_id: group_id.into(), bot_id: bot_id.into() })?;
            group.members.remove(pos);
            if group.default_bot_id.as_deref() == Some(bot_id) {
                group.default_bot_id = None;
            }
            group.revision = group.revision.saturating_add(1);
            group.updated_at = now;
            Ok(group.clone())
        })?;
        if self.last_responder_by_group.get(group_id).map(String::as_str) == Some(bot_id) {
            self.last_responder_by_group.remove(group_id);
        }
        let (running_to_abort, _, _) = self.stop_matching_turns(group_id, Some(bot_id), now);
        Ok((updated, running_to_abort))
    }

    pub fn reserve_group_turns(
        &mut self,
        input: ReserveGroupTurnsInput,
        member_statuses: &[GroupMemberStatus],
    ) -> Result<GroupTurnReservation, GroupError> {
        if input.text.trim().is_empty() {
            return Err(GroupError::InvalidInput("group message text cannot be empty".into()));
        }
        let client_msg_id = clean_opt(input.client_message_id);
        let group = self.require_group(&input.group_id)?.clone();

        if let Some(ref cid) = client_msg_id {
            if let Some(dedup) = self.find_idempotent_reservation(&group, cid)? {
                return Ok(dedup);
            }
        }
        if input.expected_revision != group.revision {
            return Err(GroupError::RevisionConflict {
                group_id: input.group_id,
                expected: input.expected_revision,
                actual: group.revision,
            });
        }

        let last_responder = self.last_responder_by_group.get(&input.group_id).map(String::as_str);
        let targets = member_targets(resolve_target_members(&group, &input.text, member_statuses, last_responder));
        let next_sequence = group.last_sequence.saturating_add(1);
        let now = now_ms();
        let message = BotGroupMessage {
            id: mt_host::mint_id("gmsg"),
            client_message_id: client_msg_id.clone(),
            sequence: next_sequence,
            author: BotGroupMessageAuthor::Owner,
            bot_id: None,
            bot_name: None,
            text: input.text,
            hop_count: 0,
            created_at: now,
            extra: serde_json::Map::new(),
        };
        self.store.append_message(Path::new(&group.home_path), &message)?;
        self.mutate_groups(|groups| {
            let g = find_group_mut(groups, &input.group_id)?;
            g.last_sequence = next_sequence;
            g.updated_at = now;
            Ok(())
        })?;

        let turns = self.push_queued_turns(&input.group_id, targets, next_sequence, group.revision, 0, now);
        let reservation = GroupTurnReservation {
            group_id: input.group_id.clone(),
            revision: group.revision,
            message,
            turns,
            deduplicated: false,
        };
        if let Some(cid) = client_msg_id {
            self.idempotency_cache.insert((input.group_id, cid), reservation.clone());
        }
        Ok(reservation)
    }

    pub fn mark_turn_running(&mut self, operation_id: &str) -> Result<BotGroupTurn, GroupError> {
        let turn_idx = self.find_turn_idx(operation_id)?;
        let group_id = self.turns[turn_idx].group_id.clone();
        let group = self.require_group(&group_id)?;
        if !can_dispatch_turn(group, &self.turns[turn_idx]) {
            return Err(GroupError::RevisionConflict {
                group_id,
                expected: self.turns[turn_idx].revision,
                actual: group.revision,
            });
        }
        let turn = &mut self.turns[turn_idx];
        turn.state = BotGroupTurnState::Running;
        turn.updated_at = now_ms();
        Ok(turn.clone())
    }

    pub fn complete_turn_with_reply(
        &mut self,
        operation_id: &str,
        bot_name: Option<String>,
        reply_text: String,
    ) -> Result<BotGroupMessage, GroupError> {
        let turn_idx = self.find_turn_idx(operation_id)?;
        let turn = self.turns[turn_idx].clone();
        if !turn.state.is_active() {
            return Err(GroupError::InvalidInput(format!("cannot complete turn '{operation_id}' in state {:?}", turn.state)));
        }
        let group = self.require_group(&turn.group_id)?;
        let now = now_ms();
        let next_sequence = group.last_sequence.saturating_add(1);
        let message = BotGroupMessage {
            id: mt_host::mint_id("gmsg"),
            client_message_id: None,
            sequence: next_sequence,
            author: BotGroupMessageAuthor::Bot,
            bot_id: Some(turn.bot_id.clone()),
            bot_name,
            text: reply_text,
            hop_count: turn.hop_count,
            created_at: now,
            extra: serde_json::Map::new(),
        };
        let home_path = PathBuf::from(&group.home_path);
        self.store.append_message(&home_path, &message)?;
        self.mutate_groups(|groups| {
            let g = find_group_mut(groups, &turn.group_id)?;
            g.last_sequence = next_sequence;
            g.updated_at = now;
            if let Some(member) = g.members.iter_mut().find(|m| m.bot_id == turn.bot_id) {
                member.last_seen_sequence = next_sequence;
            }
            Ok(())
        })?;
        self.last_responder_by_group.insert(turn.group_id, turn.bot_id);
        self.turns[turn_idx].state = BotGroupTurnState::Completed;
        self.turns[turn_idx].updated_at = now;
        Ok(message)
    }

    pub fn mark_turn_failed(&mut self, operation_id: &str) -> Result<BotGroupTurn, GroupError> {
        let turn_idx = self.find_turn_idx(operation_id)?;
        let turn = &mut self.turns[turn_idx];
        if !turn.state.is_active() {
            return Err(GroupError::InvalidInput(format!("cannot fail turn '{operation_id}' in state {:?}", turn.state)));
        }
        turn.state = BotGroupTurnState::Failed;
        turn.updated_at = now_ms();
        Ok(turn.clone())
    }

    pub fn stop_group(&mut self, group_id: &str, target_bot_id: Option<&str>) -> Result<StopGroupResult, GroupError> {
        let existing = self.require_group(group_id)?;
        if let Some(target_id) = target_bot_id {
            let is_member = existing.members.iter().any(|m| m.bot_id == target_id);
            let has_turns = self.turns.iter().any(|t| t.group_id == group_id && t.bot_id == target_id);
            if !is_member && !has_turns {
                return Err(GroupError::MemberNotFound { group_id: group_id.into(), bot_id: target_id.into() });
            }
        }
        let now = now_ms();
        let (new_revision, stopped_through_sequence) = self.mutate_groups(|groups| {
            let g = find_group_mut(groups, group_id)?;
            g.revision = g.revision.saturating_add(1);
            if target_bot_id.is_none() {
                g.stopped_through_sequence = g.last_sequence;
            }
            g.updated_at = now;
            Ok((g.revision, g.stopped_through_sequence))
        })?;
        let (running_session_ids_to_abort, stopped_queued_count, stopped_running_count) =
            self.stop_matching_turns(group_id, target_bot_id, now);
        Ok(StopGroupResult {
            group_id: group_id.into(),
            new_revision,
            stopped_through_sequence,
            running_session_ids_to_abort,
            stopped_queued_count,
            stopped_running_count,
        })
    }

    pub fn reserve_peer_mention_relay(
        &mut self,
        input: PeerMentionRelayInput,
        member_statuses: &[GroupMemberStatus],
    ) -> Result<PeerMentionRelayResult, GroupError> {
        let group = self.require_group(&input.group_id)?.clone();
        let skip = |reason| Ok(PeerMentionRelayResult { turns: Vec::new(), skipped_reason: Some(reason) });
        if !group.allow_peer_mentions {
            return skip(PeerRelaySkipReason::Disabled);
        }
        if input.current_hop >= MAX_PEER_MENTION_HOPS {
            return skip(PeerRelaySkipReason::MaxHopsReached);
        }
        if input.source_revision != group.revision || input.source_sequence <= group.stopped_through_sequence {
            return skip(PeerRelaySkipReason::StoppedOrStaleRevision);
        }
        let targets = member_targets(active_mentioned_members(
            &group,
            &input.reply_text,
            member_statuses,
            Some(&input.source_bot_id),
        ));
        if targets.is_empty() {
            return skip(PeerRelaySkipReason::NoEligibleMentions);
        }
        let turns = self.push_queued_turns(
            &group.id,
            targets,
            input.source_sequence,
            group.revision,
            input.current_hop.saturating_add(1),
            now_ms(),
        );
        Ok(PeerMentionRelayResult { turns, skipped_reason: None })
    }

    pub fn build_delta_context_for_member(
        &self,
        group_id: &str,
        bot_id: &str,
        trigger_seq: u64,
        budget_bytes: usize,
    ) -> Result<GroupDeltaContext, GroupError> {
        let group = self.require_group(group_id)?;
        let member = group
            .members
            .iter()
            .find(|m| m.bot_id == bot_id)
            .ok_or_else(|| GroupError::MemberNotFound { group_id: group_id.into(), bot_id: bot_id.into() })?;
        build_group_delta_context(Path::new(&group.home_path), member.last_seen_sequence, trigger_seq, budget_bytes)
    }

    pub fn read_group_md(&self, group_id: &str) -> Result<String, GroupError> {
        self.require_group(group_id)?;
        self.store.read_group_md(group_id)
    }

    pub fn write_group_md(&self, group_id: &str, content: &str) -> Result<(), GroupError> {
        self.require_group(group_id)?;
        self.store.write_group_md(group_id, content)
    }

    pub fn list_artifacts(&self, group_id: &str, rel_dir: Option<&str>) -> Result<Vec<BotGroupArtifactEntry>, GroupError> {
        self.require_group(group_id)?;
        self.store.list_artifacts(group_id, rel_dir)
    }

    pub fn read_artifact(&self, group_id: &str, rel_path: &str) -> Result<BotGroupArtifactContent, GroupError> {
        self.require_group(group_id)?;
        self.store.read_artifact(group_id, rel_path)
    }

    pub fn write_artifact(&self, group_id: &str, rel_path: &str, content: &str) -> Result<BotGroupArtifactEntry, GroupError> {
        self.require_group(group_id)?;
        self.store.write_artifact(group_id, rel_path, content)
    }

    pub fn delete_artifact(&self, group_id: &str, rel_path: &str) -> Result<(), GroupError> {
        self.require_group(group_id)?;
        self.store.delete_artifact(group_id, rel_path)
    }
}

fn find_group_mut<'a>(groups: &'a mut [BotGroup], group_id: &str) -> Result<&'a mut BotGroup, GroupError> {
    groups.iter_mut().find(|g| g.id == group_id).ok_or_else(|| GroupError::NotFound(group_id.into()))
}

fn member_targets(members: Vec<&BotGroupMember>) -> Vec<(String, String)> {
    members.into_iter().map(|m| (m.bot_id.clone(), m.session_id.clone())).collect()
}
