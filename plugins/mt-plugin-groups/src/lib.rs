//! MultiTerminals Bot Groups plugin (`mt-plugin-groups`).
//!
//! Independent secondary Rust plugin crate gated by the `plugin-groups` Cargo feature.
//! Registers a `BotsGroupExtension` bridge on `mt-plugin-bots`.

pub mod groups;

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Deserializer, Serialize};

use mt_host::lock::LockOrRecover;
use mt_host::log::log;

use mt_plugin_bots::observability::{
    extract_snippet, file_mtime_ms, normalize_path_key, BotTranscriptSearchHit,
    MAX_SEARCH_FILES_PER_KIND, MAX_SEARCH_FILE_BYTES, MAX_SEARCH_LINES_PER_FILE,
    MAX_SEARCH_LINE_BYTES,
};
use mt_plugin_bots::types::BotRecord;
use mt_plugin_bots::{abort_sessions_async, BotsGroupExtension, BotsService};

use self::groups::{
    BotGroup, BotGroupArtifactContent, BotGroupArtifactEntry, BotGroupMessage,
    BotGroupMessageAuthor, BotGroupReplyMode, BotGroupTurn, BotGroupTurnState,
    CreateBotGroupInput, GroupDeltaContext, GroupError, GroupManager, GroupMemberStatus,
    GroupTurnReservation, PeerMentionRelayInput, ReserveGroupTurnsInput, StopGroupResult,
    UpdateBotGroupInput, DEFAULT_DELTA_CONTEXT_BUDGET_BYTES, MAX_PEER_MENTION_HOPS,
};

fn deserialize_double_option<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupCreateInput {
    pub name: String,
    #[serde(default)]
    pub reply_mode: Option<BotGroupReplyMode>,
    #[serde(default)]
    pub default_bot_id: Option<String>,
    #[serde(default)]
    pub member_bot_ids: Vec<String>,
    #[serde(default)]
    pub allow_peer_mentions: Option<bool>,
    #[serde(default)]
    pub group_md: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BotGroupUpdateInput {
    pub name: Option<String>,
    pub reply_mode: Option<BotGroupReplyMode>,
    #[serde(deserialize_with = "deserialize_double_option")]
    pub default_bot_id: Option<Option<String>>,
    pub allow_peer_mentions: Option<bool>,
    pub group_md: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotGroupMessagesResponse {
    pub group_id: String,
    pub revision: u64,
    pub messages: Vec<BotGroupMessage>,
    pub total: usize,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_sequence: Option<u64>,
    pub skipped_corrupt_lines: usize,
    #[serde(default)]
    pub active_turns: Vec<BotGroupTurn>,
    #[serde(default)]
    pub turns: Vec<BotGroupTurn>,
}

pub type BotGroupSendResult = GroupTurnReservation;
pub type BotGroupStopResult = StopGroupResult;

pub(crate) fn clean_opt(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn collect_member_statuses(bots: &[BotRecord]) -> Vec<GroupMemberStatus> {
    bots.iter()
        .map(|b| GroupMemberStatus { bot_id: b.id.clone(), name: b.name.clone(), status: b.status })
        .collect()
}

fn build_group_turn_prompt(
    preamble: &str,
    bot: &BotRecord,
    group: &BotGroup,
    delta: &GroupDeltaContext,
    member_names: &[String],
    turn: &BotGroupTurn,
) -> String {
    let mut out = String::new();
    if !preamble.trim().is_empty() {
        out.push_str(preamble.trim_end());
        out.push_str("\n\n");
    }
    let artifacts_dir = Path::new(&group.home_path).join("artifacts");
    let _ = writeln!(out, "## Bot Group Context");
    let _ = writeln!(out, "- Group: {} (`{}`)", group.name, group.id);
    let _ = writeln!(out, "- You are: **{}** (`{}`)", bot.name, bot.id);
    if !member_names.is_empty() {
        let _ = writeln!(out, "- Members: {}", member_names.join(", "));
    }
    let _ = writeln!(out, "- Shared group directory: `{}`", group.home_path);
    let _ = writeln!(out, "- Shared artifacts directory: `{}`", artifacts_dir.display());
    if group.allow_peer_mentions && turn.hop_count < MAX_PEER_MENTION_HOPS {
        let _ = writeln!(
            out,
            "- Peer mentions are enabled (hop {}/{}): you may mention another member with `@BotName` to hand off, but never mention yourself.",
            turn.hop_count, MAX_PEER_MENTION_HOPS
        );
    } else if group.allow_peer_mentions {
        out.push_str("- Peer relay hop limit reached: respond directly to the owner without mentioning other bots.\n");
    } else {
        out.push_str("- Peer mentions are disabled: respond directly to the owner.\n");
    }
    out.push_str("\n### Incremental Group Transcript\n");
    if delta.text.trim().is_empty() {
        out.push_str("(No prior messages in this window.)\n");
    } else {
        out.push_str(&delta.text);
        if !delta.text.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str("\nPlease reply concisely in the group thread.");
    out
}

fn search_group_messages_file(
    path: &Path,
    group_id: &str,
    group_name: &str,
    bot_filter: Option<&str>,
    query_lower: &str,
    max_hits: usize,
    hits: &mut Vec<BotTranscriptSearchHit>,
) {
    let Ok(file) = File::open(path) else { return };
    let mut reader = BufReader::new(file.take(MAX_SEARCH_FILE_BYTES));
    let mut buf = Vec::with_capacity(512);
    for line_index in 0..MAX_SEARCH_LINES_PER_FILE {
        if hits.len() >= max_hits {
            break;
        }
        buf.clear();
        if !matches!(reader.read_until(b'\n', &mut buf), Ok(n) if n > 0) {
            break;
        }
        if buf.len() > MAX_SEARCH_LINE_BYTES {
            continue;
        }
        let Ok(raw) = std::str::from_utf8(&buf) else { continue };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<BotGroupMessage>(trimmed) else { continue };
        if bot_filter.is_some_and(|bid| msg.bot_id.as_deref() != Some(bid)) {
            continue;
        }
        let Some(snippet) = extract_snippet(&msg.text, query_lower) else { continue };
        let role = match msg.author {
            BotGroupMessageAuthor::Owner => "owner",
            BotGroupMessageAuthor::Bot => "assistant",
            BotGroupMessageAuthor::System => "system",
        };
        hits.push(BotTranscriptSearchHit {
            source: "group".into(),
            bot_id: msg.bot_id,
            bot_name: msg.bot_name,
            group_id: Some(group_id.into()),
            group_name: Some(group_name.into()),
            run_id: None,
            automation_id: None,
            role: role.into(),
            timestamp: msg.created_at,
            line_index,
            snippet,
        });
    }
}

static GLOBAL: OnceLock<Arc<GroupsService>> = OnceLock::new();

pub struct GroupsService {
    bots: Arc<BotsService>,
    manager: Mutex<GroupManager>,
    enabled: AtomicBool,
}

impl GroupsService {
    pub fn new(bots: Arc<BotsService>, enabled: bool) -> Arc<Self> {
        let manager = GroupManager::open(bots.data_dir());
        Arc::new(Self {
            bots,
            manager: Mutex::new(manager),
            enabled: AtomicBool::new(enabled),
        })
    }

    #[doc(hidden)]
    pub fn new_for_test(bots: Arc<BotsService>) -> Arc<Self> {
        let svc = Self::new(Arc::clone(&bots), true);
        bots.set_group_extension(Arc::clone(&svc) as Arc<dyn BotsGroupExtension>);
        svc
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    fn is_active(&self) -> bool {
        self.is_enabled() && !self.bots.is_shutting_down()
    }

    fn with_mgr<R>(&self, f: impl FnOnce(&mut GroupManager) -> Result<R, GroupError>) -> Result<R, String> {
        f(&mut self.manager.lock_or_recover()).map_err(String::from)
    }

    pub fn set_enabled(&self, enabled: bool) {
        let was = self.enabled.swap(enabled, Ordering::AcqRel);
        if enabled {
            if !was && self.bots.is_enabled() {
                self.bots.emit_changed("groups_plugin_enabled");
            }
            return;
        }
        let mut session_ids = Vec::new();
        {
            let mut mgr = self.manager.lock_or_recover();
            let active_group_ids: Vec<String> = mgr
                .list_groups()
                .iter()
                .filter(|g| mgr.turns_for_group(&g.id).iter().any(|t| t.state.is_active()))
                .map(|g| g.id.clone())
                .collect();
            for group_id in active_group_ids {
                if let Ok(stopped) = mgr.stop_group(&group_id, None) {
                    for sid in stopped.running_session_ids_to_abort {
                        if !session_ids.contains(&sid) {
                            session_ids.push(sid);
                        }
                    }
                }
            }
        }
        abort_sessions_async(session_ids);
        if was && self.bots.is_enabled() {
            self.bots.emit_changed("groups_plugin_disabled");
        }
    }

    pub fn group_list(&self) -> Vec<BotGroup> {
        self.manager.lock_or_recover().list_groups().to_vec()
    }

    pub fn group_create(&self, input: BotGroupCreateInput) -> Result<BotGroup, String> {
        let bots = self.bots.list_bots();
        for bot_id in &input.member_bot_ids {
            if !bots.iter().any(|b| b.id == *bot_id) {
                return Err(format!("bot not found: {bot_id}"));
            }
        }
        let default_bot_id = clean_opt(input.default_bot_id);
        if let Some(ref def_id) = default_bot_id {
            if !bots.iter().any(|b| b.id == *def_id) {
                return Err(format!("default bot not found: {def_id}"));
            }
        }
        let created = self.with_mgr(|mgr| {
            mgr.create_group(CreateBotGroupInput {
                name: input.name,
                reply_mode: input.reply_mode.unwrap_or_default(),
                default_bot_id,
                member_bot_ids: input.member_bot_ids,
                allow_peer_mentions: input.allow_peer_mentions,
                group_md: input.group_md,
            })
        })?;
        self.bots.emit_changed("group_created");
        Ok(created)
    }

    pub fn group_update(&self, id: &str, patch: BotGroupUpdateInput) -> Result<BotGroup, String> {
        let default_bot_id = patch.default_bot_id.map(clean_opt);
        if let Some(Some(ref def_id)) = default_bot_id {
            if self.bots.get_bot(def_id).is_none() {
                return Err(format!("default bot not found: {def_id}"));
            }
        }
        let updated = self.with_mgr(|mgr| {
            mgr.update_group(
                id,
                UpdateBotGroupInput {
                    name: patch.name,
                    reply_mode: patch.reply_mode,
                    default_bot_id,
                    allow_peer_mentions: patch.allow_peer_mentions,
                    group_md: patch.group_md,
                },
            )
        })?;
        self.bots.emit_changed("group_updated");
        Ok(updated)
    }

    pub fn group_delete(&self, id: &str, delete_files: bool) -> Result<(), String> {
        let sessions_to_abort = self.with_mgr(|mgr| {
            let active: Vec<String> = mgr
                .turns_for_group(id)
                .into_iter()
                .filter(|t| t.state == BotGroupTurnState::Running)
                .map(|t| t.session_id)
                .collect();
            mgr.delete_group(id, delete_files)?;
            Ok(active)
        })?;
        abort_sessions_async(sessions_to_abort);
        self.bots.emit_changed("group_deleted");
        Ok(())
    }

    pub fn group_member_add(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, String> {
        if self.bots.get_bot(bot_id).is_none() {
            return Err(format!("bot not found: {bot_id}"));
        }
        let updated = self.with_mgr(|mgr| mgr.add_member(group_id, bot_id))?;
        self.bots.emit_changed("group_member_added");
        Ok(updated)
    }

    pub fn group_member_remove(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, String> {
        let (updated, sessions_to_abort) = self.with_mgr(|mgr| mgr.remove_member(group_id, bot_id))?;
        abort_sessions_async(sessions_to_abort);
        self.bots.emit_changed("group_member_removed");
        Ok(updated)
    }

    pub fn group_messages_page(
        &self,
        group_id: &str,
        before_sequence: Option<u64>,
        limit: Option<usize>,
    ) -> Result<BotGroupMessagesResponse, String> {
        self.with_mgr(|mgr| {
            let revision = mgr
                .get_group(group_id)
                .ok_or_else(|| GroupError::NotFound(group_id.into()))?
                .revision;
            let page = mgr.store().read_messages_page(group_id, before_sequence, limit)?;
            let turns = mgr.turns_for_group(group_id);
            let active_turns = turns.iter().filter(|t| t.state.is_active()).cloned().collect();
            Ok(BotGroupMessagesResponse {
                group_id: group_id.into(),
                revision,
                messages: page.messages,
                total: page.total,
                has_more: page.has_more,
                next_before_sequence: page.next_before_sequence,
                skipped_corrupt_lines: page.skipped_corrupt_lines,
                active_turns,
                turns,
            })
        })
    }

    pub fn group_send(
        self: &Arc<Self>,
        group_id: &str,
        text: String,
        client_message_id: Option<String>,
        expected_revision: Option<u64>,
    ) -> Result<BotGroupSendResult, String> {
        let statuses = collect_member_statuses(&self.bots.list_bots());
        let reservation = self.with_mgr(|mgr| {
            let current_revision = mgr
                .get_group(group_id)
                .ok_or_else(|| GroupError::NotFound(group_id.into()))?
                .revision;
            mgr.reserve_group_turns(
                ReserveGroupTurnsInput {
                    group_id: group_id.into(),
                    text,
                    client_message_id: clean_opt(client_message_id),
                    expected_revision: expected_revision.unwrap_or(current_revision),
                },
                &statuses,
            )
        })?;
        self.bots.emit_changed("group_message_sent");
        if !reservation.deduplicated && !reservation.turns.is_empty() {
            self.spawn_group_turns(reservation.turns.clone());
        }
        Ok(reservation)
    }

    pub fn group_stop(&self, group_id: &str, bot_id: Option<&str>) -> Result<BotGroupStopResult, String> {
        let res = self.with_mgr(|mgr| mgr.stop_group(group_id, bot_id))?;
        abort_sessions_async(res.running_session_ids_to_abort.clone());
        self.bots.emit_changed("group_stopped");
        Ok(res)
    }

    pub fn group_md_read(&self, group_id: &str) -> Result<String, String> {
        self.with_mgr(|mgr| mgr.read_group_md(group_id))
    }

    pub fn group_md_write(&self, group_id: &str, content: &str) -> Result<(), String> {
        self.with_mgr(|mgr| mgr.write_group_md(group_id, content))?;
        self.bots.emit_changed("group_updated");
        Ok(())
    }

    pub fn group_artifacts_list(&self, group_id: &str, rel_dir: Option<&str>) -> Result<Vec<BotGroupArtifactEntry>, String> {
        self.with_mgr(|mgr| mgr.list_artifacts(group_id, rel_dir))
    }

    pub fn group_artifact_read(&self, group_id: &str, rel_path: &str) -> Result<BotGroupArtifactContent, String> {
        self.with_mgr(|mgr| mgr.read_artifact(group_id, rel_path))
    }

    pub fn group_artifact_write(&self, group_id: &str, rel_path: &str, content: &str) -> Result<BotGroupArtifactEntry, String> {
        self.with_mgr(|mgr| mgr.write_artifact(group_id, rel_path, content))
    }

    pub fn group_artifact_delete(&self, group_id: &str, rel_path: &str) -> Result<(), String> {
        self.with_mgr(|mgr| mgr.delete_artifact(group_id, rel_path))
    }

    fn spawn_group_turns(self: &Arc<Self>, turns: Vec<BotGroupTurn>) {
        if !self.is_active() {
            let mut mgr = self.manager.lock_or_recover();
            for turn in turns {
                let _ = mgr.mark_turn_failed(&turn.operation_id);
            }
            return;
        }
        for turn in turns {
            let svc = Arc::clone(self);
            let op_id = turn.operation_id.clone();
            let res = std::thread::Builder::new()
                .name("mt-bot-group-turn".into())
                .spawn(move || svc.execute_group_turn(turn));
            if let Err(err) = res {
                log("groups", "failed to spawn bot group turn thread", Some(&format!("{op_id}: {err}")));
                let _ = self.manager.lock_or_recover().mark_turn_failed(&op_id);
                self.bots.emit_changed("group_turn_failed");
            }
        }
    }

    fn execute_group_turn(self: &Arc<Self>, turn: BotGroupTurn) {
        if !self.is_active() {
            return;
        }
        let all_bots = self.bots.list_bots();
        let (bot, group, delta, member_names) = {
            let mut mgr = self.manager.lock_or_recover();
            if mgr.mark_turn_running(&turn.operation_id).is_err() {
                return;
            }
            let Some(bot) = all_bots.iter().find(|b| b.id == turn.bot_id).cloned() else {
                let _ = mgr.mark_turn_failed(&turn.operation_id);
                return;
            };
            let Some(group) = mgr.get_group(&turn.group_id).cloned() else { return };
            let delta = mgr
                .build_delta_context_for_member(&turn.group_id, &turn.bot_id, turn.sequence, DEFAULT_DELTA_CONTEXT_BUDGET_BYTES)
                .unwrap_or_default();
            let names: Vec<String> = group
                .members
                .iter()
                .filter_map(|m| all_bots.iter().find(|b| b.id == m.bot_id).map(|b| b.name.clone()))
                .collect();
            (bot, group, delta, names)
        };

        self.bots.emit_changed("group_turn_running");
        let preamble = self.bots.preamble_for_bot(&bot.id, false).unwrap_or_default();
        let prompt = build_group_turn_prompt(&preamble, &bot, &group, &delta, &member_names, &turn);
        match self.bots.execute_group_bot_turn(
            bot.clone(),
            &group.id,
            &group.name,
            &turn.operation_id,
            &turn.session_id,
            prompt,
        ) {
            Ok(reply_text) => self.commit_group_turn_reply(&turn, &bot, reply_text),
            Err(err) => {
                log("groups", "bot group turn execution failed", Some(&format!("{}: {err}", turn.operation_id)));
                let mut mgr = self.manager.lock_or_recover();
                if mgr.get_turn(&turn.operation_id).is_some_and(|t| t.state == BotGroupTurnState::Running) {
                    let _ = mgr.mark_turn_failed(&turn.operation_id);
                }
                drop(mgr);
                self.bots.emit_changed("group_turn_failed");
            }
        }
    }

    fn commit_group_turn_reply(self: &Arc<Self>, turn: &BotGroupTurn, bot: &BotRecord, reply_text: String) {
        let final_text = if reply_text.trim().is_empty() { "(no response)".into() } else { reply_text };
        let bots_snapshot = self.bots.list_bots();
        let relay_turns = {
            let mut mgr = self.manager.lock_or_recover();
            if !self.is_active() {
                return;
            }
            let allow_peer = match mgr.get_group(&turn.group_id) {
                Some(g)
                    if g.revision == turn.revision
                        && turn.sequence > g.stopped_through_sequence
                        && mgr.get_turn(&turn.operation_id).is_some_and(|t| t.state == BotGroupTurnState::Running) =>
                {
                    g.allow_peer_mentions
                }
                _ => return,
            };
            let reply_msg = match mgr.complete_turn_with_reply(&turn.operation_id, Some(bot.name.clone()), final_text.clone()) {
                Ok(msg) => msg,
                Err(err) => {
                    log("groups", "failed to commit bot group reply", Some(&format!("{}: {err}", turn.operation_id)));
                    return;
                }
            };
            if allow_peer {
                let statuses = collect_member_statuses(&bots_snapshot);
                mgr.reserve_peer_mention_relay(
                    PeerMentionRelayInput {
                        group_id: turn.group_id.clone(),
                        source_bot_id: turn.bot_id.clone(),
                        source_sequence: reply_msg.sequence,
                        source_revision: turn.revision,
                        current_hop: turn.hop_count,
                        reply_text: final_text,
                    },
                    &statuses,
                )
                .map(|r| r.turns)
                .unwrap_or_else(|err| {
                    log("groups", "peer mention relay skipped with error", Some(&format!("{}: {err}", turn.operation_id)));
                    Vec::new()
                })
            } else {
                Vec::new()
            }
        };
        self.bots.emit_changed("group_turn_completed");
        if !relay_turns.is_empty() && self.is_active() {
            self.spawn_group_turns(relay_turns);
        }
    }
}

impl BotsGroupExtension for GroupsService {
    fn list_groups_json(&self) -> Vec<serde_json::Value> {
        if !self.is_enabled() {
            return Vec::new();
        }
        self.group_list().into_iter().filter_map(|g| serde_json::to_value(g).ok()).collect()
    }

    fn on_bot_deleted(&self, bot_id: &str) -> Vec<String> {
        let mut mgr = self.manager.lock_or_recover();
        let group_ids: Vec<String> = mgr
            .list_groups()
            .iter()
            .filter(|g| g.members.iter().any(|m| m.bot_id == bot_id))
            .map(|g| g.id.clone())
            .collect();
        group_ids
            .into_iter()
            .filter_map(|gid| mgr.remove_member(&gid, bot_id).ok())
            .flat_map(|(_, abort_ids)| abort_ids)
            .collect()
    }

    fn search_group_transcripts(
        &self,
        data_dir: &Path,
        bot_id: Option<&str>,
        group_id: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Vec<BotTranscriptSearchHit> {
        let trimmed_query = query.trim();
        if !self.is_enabled() || trimmed_query.is_empty() || limit == 0 {
            return Vec::new();
        }
        let query_lower = trimmed_query.to_lowercase();
        let bot_filter = bot_id.map(str::trim).filter(|s| !s.is_empty());
        let group_filter = group_id.map(str::trim).filter(|s| !s.is_empty());

        let (mut seen_paths, mut known_ids, mut targets) = (HashSet::new(), HashSet::new(), Vec::new());
        let mut push_target = |msg_path: PathBuf, gid: String, gname: String, fallback_mtime: u64| {
            if msg_path.is_file() && seen_paths.insert(normalize_path_key(&msg_path)) {
                let mtime = fs::metadata(&msg_path).map(|m| file_mtime_ms(&m)).unwrap_or(fallback_mtime);
                targets.push((msg_path, gid, gname, mtime));
            }
        };

        for group in self.group_list() {
            known_ids.insert(group.id.clone());
            if group_filter.is_some_and(|f| group.id != f) {
                continue;
            }
            push_target(Path::new(&group.home_path).join("messages.jsonl"), group.id, group.name, group.updated_at);
        }
        if let Ok(entries) = fs::read_dir(data_dir.join("bots").join("groups")) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    continue;
                }
                let gid = entry.file_name().to_string_lossy().into_owned();
                if known_ids.contains(&gid) || group_filter.is_some_and(|f| gid != f) {
                    continue;
                }
                push_target(entry.path().join("messages.jsonl"), gid.clone(), gid, 0);
            }
        }

        targets.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.1.cmp(&b.1)));
        targets.truncate(MAX_SEARCH_FILES_PER_KIND);
        let mut hits = Vec::new();
        for (path, gid, gname, _) in targets {
            if hits.len() >= limit {
                break;
            }
            search_group_messages_file(&path, &gid, &gname, bot_filter, &query_lower, limit, &mut hits);
        }
        hits
    }
}

/// Initialize the global Bot Groups plugin. Must be called after `mt_plugin_bots::init(...)`.
pub fn init(enabled: bool) {
    let Some(bots_svc) = mt_plugin_bots::service() else {
        log("groups", "mt_plugin_groups::init called before mt_plugin_bots::init; ignoring", None);
        return;
    };
    let svc = GroupsService::new(Arc::clone(bots_svc), enabled);
    mt_plugin_bots::register_group_extension(Arc::clone(&svc) as Arc<dyn BotsGroupExtension>);
    if GLOBAL.set(svc).is_err() {
        log("groups", "groups::init called more than once; ignoring", None);
    }
}

pub fn set_enabled(enabled: bool) {
    if let Some(svc) = GLOBAL.get() {
        svc.set_enabled(enabled);
    }
}

pub fn is_enabled() -> bool {
    GLOBAL.get().is_some_and(|svc| svc.is_enabled())
}

pub fn service() -> Option<&'static Arc<GroupsService>> {
    GLOBAL.get()
}
