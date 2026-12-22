//! Direct backend wiring to `mt-plugin-groups` (no Tauri, no JSON IPC).
//! Supports `Dispatch` (live `GroupsService`) and `StoreOnly` (`GroupManager` + `BotStore`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mt_host::lock::LockOrRecover;
use mt_plugin_bots::store::BotStore;
use mt_plugin_bots::types::BotRecord;
use mt_plugin_bots::BotsService;
use mt_plugin_groups::groups::{
    BotGroup, BotGroupArtifactContent, BotGroupArtifactEntry, BotGroupMessage, BotGroupReplyMode,
    BotGroupTurn, BotGroupTurnState, CreateBotGroupInput, GroupManager, GroupMemberStatus,
    ReserveGroupTurnsInput, UpdateBotGroupInput,
};
use mt_plugin_groups::GroupsService;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendMode {
    Dispatch,
    StoreOnly,
}

impl BackendMode {
    pub fn label(self) -> &'static str {
        match self {
            BackendMode::Dispatch => "Live dispatch",
            BackendMode::StoreOnly => "Store only (dispatch unavailable)",
        }
    }

    pub fn dispatch_available(self) -> bool {
        self == BackendMode::Dispatch
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreateGroupRequest {
    pub name: String,
    pub reply_mode: Option<BotGroupReplyMode>,
    pub default_bot_id: Option<String>,
    pub member_bot_ids: Vec<String>,
    pub allow_peer_mentions: Option<bool>,
    pub group_md: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateGroupRequest {
    pub name: Option<String>,
    pub reply_mode: Option<BotGroupReplyMode>,
    pub default_bot_id: Option<Option<String>>,
    pub allow_peer_mentions: Option<bool>,
    pub group_md: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessagesPage {
    pub group_id: String,
    pub revision: u64,
    pub messages: Vec<BotGroupMessage>,
    pub total: usize,
    pub has_more: bool,
    pub next_before_sequence: Option<u64>,
    pub skipped_corrupt_lines: usize,
    pub turns: Vec<BotGroupTurn>,
    pub active_turns: Vec<BotGroupTurn>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendOutcome {
    pub group_id: String,
    pub revision: u64,
    pub message: BotGroupMessage,
    pub turns: Vec<BotGroupTurn>,
    pub deduplicated: bool,
    pub dispatched: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopOutcome {
    pub group_id: String,
    pub new_revision: u64,
    pub stopped_through_sequence: u64,
    pub running_session_ids_to_abort: Vec<String>,
    pub stopped_queued_count: usize,
    pub stopped_running_count: usize,
}

#[derive(Clone)]
enum BackendInner {
    Dispatch(Arc<GroupsService>),
    Store(Arc<Mutex<GroupManager>>),
}

/// Thread-safe, cloneable handle to the groups backend.
#[derive(Clone)]
pub struct GroupsBackend {
    data_dir: PathBuf,
    inner: BackendInner,
}

impl GroupsBackend {
    pub fn open(data_dir: &Path) -> Self {
        match mt_plugin_groups::service() {
            Some(service) => Self::with_service(data_dir, Arc::clone(service)),
            None => Self::open_store(data_dir),
        }
    }

    pub fn open_store(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            inner: BackendInner::Store(Arc::new(Mutex::new(GroupManager::open(data_dir)))),
        }
    }

    pub fn with_service(data_dir: &Path, service: Arc<GroupsService>) -> Self {
        Self { data_dir: data_dir.to_path_buf(), inner: BackendInner::Dispatch(service) }
    }

    pub fn with_bots_service(data_dir: &Path, bots: Arc<BotsService>) -> Self {
        Self::with_service(data_dir, GroupsService::new(bots, true))
    }

    pub fn mode(&self) -> BackendMode {
        match self.inner {
            BackendInner::Dispatch(_) => BackendMode::Dispatch,
            BackendInner::Store(_) => BackendMode::StoreOnly,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn list_bots(&self) -> Vec<BotRecord> {
        BotStore::new(&self.data_dir).load_registry().bots
    }

    pub fn list_groups(&self) -> Result<Vec<BotGroup>, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => Ok(svc.group_list()),
            BackendInner::Store(mgr) => Ok(mgr.lock_or_recover().list_groups().to_vec()),
        }
    }

    pub fn create_group(&self, req: CreateGroupRequest) -> Result<BotGroup, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_create(mt_plugin_groups::BotGroupCreateInput {
                name: req.name,
                reply_mode: req.reply_mode,
                default_bot_id: req.default_bot_id,
                member_bot_ids: req.member_bot_ids,
                allow_peer_mentions: req.allow_peer_mentions,
                group_md: req.group_md,
            }),
            BackendInner::Store(mgr) => {
                let bots = self.list_bots();
                for bot_id in &req.member_bot_ids {
                    if !bots.iter().any(|b| &b.id == bot_id) {
                        return Err(format!("bot not found: {bot_id}"));
                    }
                }
                let default_bot_id = req
                    .default_bot_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                if let Some(def_id) = default_bot_id.as_deref() {
                    if !bots.iter().any(|b| b.id == def_id) {
                        return Err(format!("default bot not found: {def_id}"));
                    }
                }
                mgr.lock_or_recover()
                    .create_group(CreateBotGroupInput {
                        name: req.name,
                        reply_mode: req.reply_mode.unwrap_or_default(),
                        default_bot_id,
                        member_bot_ids: req.member_bot_ids,
                        allow_peer_mentions: req.allow_peer_mentions,
                        group_md: req.group_md,
                    })
                    .map_err(String::from)
            }
        }
    }

    pub fn update_group(&self, id: &str, patch: UpdateGroupRequest) -> Result<BotGroup, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_update(
                id,
                mt_plugin_groups::BotGroupUpdateInput {
                    name: patch.name,
                    reply_mode: patch.reply_mode,
                    default_bot_id: patch.default_bot_id,
                    allow_peer_mentions: patch.allow_peer_mentions,
                    group_md: patch.group_md,
                },
            ),
            BackendInner::Store(mgr) => {
                let normalized_default = patch
                    .default_bot_id
                    .map(|opt| opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
                if let Some(Some(def_id)) = normalized_default.as_ref().map(|o| o.as_deref()) {
                    if !self.list_bots().iter().any(|b| b.id == def_id) {
                        return Err(format!("default bot not found: {def_id}"));
                    }
                }
                mgr.lock_or_recover()
                    .update_group(
                        id,
                        UpdateBotGroupInput {
                            name: patch.name,
                            reply_mode: patch.reply_mode,
                            default_bot_id: normalized_default,
                            allow_peer_mentions: patch.allow_peer_mentions,
                            group_md: patch.group_md,
                        },
                    )
                    .map_err(String::from)
            }
        }
    }

    pub fn delete_group(&self, id: &str, delete_files: bool) -> Result<(), String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_delete(id, delete_files),
            BackendInner::Store(mgr) => mgr.lock_or_recover().delete_group(id, delete_files).map_err(String::from),
        }
    }

    pub fn add_member(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_member_add(group_id, bot_id),
            BackendInner::Store(mgr) => {
                if !self.list_bots().iter().any(|b| b.id == bot_id) {
                    return Err(format!("bot not found: {bot_id}"));
                }
                mgr.lock_or_recover().add_member(group_id, bot_id).map_err(String::from)
            }
        }
    }

    pub fn remove_member(&self, group_id: &str, bot_id: &str) -> Result<BotGroup, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_member_remove(group_id, bot_id),
            BackendInner::Store(mgr) => mgr
                .lock_or_recover()
                .remove_member(group_id, bot_id)
                .map(|(g, _)| g)
                .map_err(String::from),
        }
    }

    pub fn messages_page(
        &self,
        group_id: &str,
        before_sequence: Option<u64>,
        limit: Option<usize>,
    ) -> Result<MessagesPage, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => {
                let p = svc.group_messages_page(group_id, before_sequence, limit)?;
                Ok(MessagesPage {
                    group_id: p.group_id,
                    revision: p.revision,
                    messages: p.messages,
                    total: p.total,
                    has_more: p.has_more,
                    next_before_sequence: p.next_before_sequence,
                    skipped_corrupt_lines: p.skipped_corrupt_lines,
                    active_turns: p.active_turns,
                    turns: p.turns,
                })
            }
            BackendInner::Store(mgr) => {
                let mgr = mgr.lock_or_recover();
                let revision = mgr
                    .get_group(group_id)
                    .ok_or_else(|| format!("bot group not found: '{group_id}'"))?
                    .revision;
                let p = mgr
                    .store()
                    .read_messages_page(group_id, before_sequence, limit)
                    .map_err(String::from)?;
                let turns = mgr.turns_for_group(group_id);
                let active_turns = turns.iter().filter(|t| t.state.is_active()).cloned().collect();
                Ok(MessagesPage {
                    group_id: group_id.to_string(),
                    revision,
                    messages: p.messages,
                    total: p.total,
                    has_more: p.has_more,
                    next_before_sequence: p.next_before_sequence,
                    skipped_corrupt_lines: p.skipped_corrupt_lines,
                    active_turns,
                    turns,
                })
            }
        }
    }

    pub fn send(
        &self,
        group_id: &str,
        text: &str,
        client_message_id: Option<&str>,
        expected_revision: Option<u64>,
    ) -> Result<SendOutcome, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => {
                let res = svc.group_send(
                    group_id,
                    text.to_string(),
                    client_message_id.map(str::to_string),
                    expected_revision,
                )?;
                let dispatched = !res.deduplicated && !res.turns.is_empty();
                Ok(SendOutcome {
                    group_id: res.group_id,
                    revision: res.revision,
                    message: res.message,
                    turns: res.turns,
                    deduplicated: res.deduplicated,
                    dispatched,
                })
            }
            BackendInner::Store(mgr) => {
                let statuses: Vec<GroupMemberStatus> = self
                    .list_bots()
                    .into_iter()
                    .map(|b| GroupMemberStatus { bot_id: b.id, name: b.name, status: b.status })
                    .collect();
                let client_msg_id = client_message_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let mut mgr = mgr.lock_or_recover();
                let current_rev = mgr
                    .get_group(group_id)
                    .ok_or_else(|| format!("bot group not found: '{group_id}'"))?
                    .revision;
                let res = mgr
                    .reserve_group_turns(
                        ReserveGroupTurnsInput {
                            group_id: group_id.to_string(),
                            expected_revision: expected_revision.unwrap_or(current_rev),
                            client_message_id: client_msg_id,
                            text: text.to_string(),
                        },
                        &statuses,
                    )
                    .map_err(String::from)?;
                if !res.deduplicated {
                    for turn in &res.turns {
                        let _ = mgr.mark_turn_failed(&turn.operation_id);
                    }
                }
                let turns = mgr
                    .turns_for_group(group_id)
                    .into_iter()
                    .filter(|t| t.sequence == res.message.sequence)
                    .collect();
                let revision = mgr.get_group(group_id).map(|g| g.revision).unwrap_or(res.revision);
                Ok(SendOutcome {
                    group_id: group_id.to_string(),
                    revision,
                    message: res.message,
                    turns,
                    deduplicated: res.deduplicated,
                    dispatched: false,
                })
            }
        }
    }

    pub fn stop(&self, group_id: &str, bot_id: Option<&str>) -> Result<StopOutcome, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => {
                let res = svc.group_stop(group_id, bot_id)?;
                Ok(StopOutcome {
                    group_id: res.group_id,
                    new_revision: res.new_revision,
                    stopped_through_sequence: res.stopped_through_sequence,
                    running_session_ids_to_abort: res.running_session_ids_to_abort,
                    stopped_queued_count: res.stopped_queued_count,
                    stopped_running_count: res.stopped_running_count,
                })
            }
            BackendInner::Store(mgr) => {
                let res = mgr.lock_or_recover().stop_group(group_id, bot_id).map_err(String::from)?;
                Ok(StopOutcome {
                    group_id: res.group_id,
                    new_revision: res.new_revision,
                    stopped_through_sequence: res.stopped_through_sequence,
                    running_session_ids_to_abort: res.running_session_ids_to_abort,
                    stopped_queued_count: res.stopped_queued_count,
                    stopped_running_count: res.stopped_running_count,
                })
            }
        }
    }

    pub fn read_group_md(&self, group_id: &str) -> Result<String, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_md_read(group_id),
            BackendInner::Store(mgr) => mgr.lock_or_recover().read_group_md(group_id).map_err(String::from),
        }
    }

    pub fn write_group_md(&self, group_id: &str, content: &str) -> Result<(), String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_md_write(group_id, content),
            BackendInner::Store(mgr) => mgr.lock_or_recover().write_group_md(group_id, content).map_err(String::from),
        }
    }

    pub fn list_artifacts(&self, group_id: &str, rel_dir: Option<&str>) -> Result<Vec<BotGroupArtifactEntry>, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_artifacts_list(group_id, rel_dir),
            BackendInner::Store(mgr) => mgr.lock_or_recover().list_artifacts(group_id, rel_dir).map_err(String::from),
        }
    }

    pub fn read_artifact(&self, group_id: &str, rel_path: &str) -> Result<BotGroupArtifactContent, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_artifact_read(group_id, rel_path),
            BackendInner::Store(mgr) => mgr.lock_or_recover().read_artifact(group_id, rel_path).map_err(String::from),
        }
    }

    pub fn write_artifact(&self, group_id: &str, rel_path: &str, content: &str) -> Result<BotGroupArtifactEntry, String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_artifact_write(group_id, rel_path, content),
            BackendInner::Store(mgr) => mgr.lock_or_recover().write_artifact(group_id, rel_path, content).map_err(String::from),
        }
    }

    pub fn delete_artifact(&self, group_id: &str, rel_path: &str) -> Result<(), String> {
        match &self.inner {
            BackendInner::Dispatch(svc) => svc.group_artifact_delete(group_id, rel_path),
            BackendInner::Store(mgr) => mgr.lock_or_recover().delete_artifact(group_id, rel_path).map_err(String::from),
        }
    }
}

pub fn has_active_turns(turns: &[BotGroupTurn]) -> bool {
    turns.iter().any(|t| matches!(t.state, BotGroupTurnState::Queued | BotGroupTurnState::Running))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use mt_plugin_bots::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
    use mt_plugin_bots::types::{
        BotCreateInput, BotRecord, BotRegistryFile, BOTS_STORE_VERSION,
    };

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-groups-{label}-{}-{}-{seq}",
            std::process::id(),
            mt_plugin_bots::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn fixture_bot(id: &str, name: &str, status: &str) -> BotRecord {
        let home = std::env::temp_dir().join(format!("mt-gpui-bot-{id}"));
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": name,
            "folder": id,
            "homePath": home.to_string_lossy().to_string(),
            "role": "",
            "avatar": name.chars().take(2).collect::<String>().to_uppercase(),
            "accentColor": "blue",
            "status": status,
            "agent": "pi",
            "permission": "acceptEdits",
            "sessions": [],
            "linkedProjects": [],
            "createdAt": 1000u64,
            "updatedAt": 1000u64
        }))
        .unwrap()
    }

    fn write_bots(dir: &Path, bots: Vec<BotRecord>) {
        let store = BotStore::new(dir);
        store
            .save_registry(&BotRegistryFile {
                version: BOTS_STORE_VERSION,
                bots,
                preserved_bots: Vec::new(),
                extra: serde_json::Map::new(),
            })
            .unwrap();
    }

    fn seed_store(label: &str) -> (PathBuf, GroupsBackend, String) {
        let dir = temp_dir(label);
        write_bots(
            &dir,
            vec![
                fixture_bot("bot-a", "Alpha", "active"),
                fixture_bot("bot-b", "Beta", "active"),
                fixture_bot("bot-c", "Gamma", "paused"),
            ],
        );
        let backend = GroupsBackend::open_store(&dir);
        assert_eq!(backend.mode(), BackendMode::StoreOnly);
        let group = backend
            .create_group(CreateGroupRequest {
                name: "Release Crew".into(),
                reply_mode: Some(BotGroupReplyMode::All),
                default_bot_id: Some("bot-a".into()),
                member_bot_ids: vec!["bot-a".into(), "bot-b".into()],
                allow_peer_mentions: Some(false),
                group_md: Some("# Release Crew\nShip cleanly.\n".into()),
            })
            .unwrap();
        (dir, backend, group.id)
    }

    #[test]
    fn store_backend_crud_persists_groups_and_membership() {
        let (dir, backend, gid) = seed_store("crud");
        let groups = backend.list_groups().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].name, "Release Crew");
        assert_eq!(groups[0].members.len(), 2);
        assert_eq!(groups[0].reply_mode, BotGroupReplyMode::All);
        assert_eq!(groups[0].default_bot_id.as_deref(), Some("bot-a"));

        let with_gamma = backend.add_member(&gid, "bot-c").unwrap();
        assert_eq!(with_gamma.members.len(), 3);
        assert!(with_gamma.revision > groups[0].revision);
        assert!(backend.add_member(&gid, "bot-missing").is_err());
        assert!(backend.add_member(&gid, "bot-c").is_err());

        let updated = backend
            .update_group(
                &gid,
                UpdateGroupRequest {
                    name: Some("Core Release".into()),
                    reply_mode: Some(BotGroupReplyMode::Mentions),
                    default_bot_id: Some(Some("bot-b".into())),
                    allow_peer_mentions: Some(true),
                    group_md: None,
                },
            )
            .unwrap();
        assert_eq!(updated.name, "Core Release");
        assert_eq!(updated.reply_mode, BotGroupReplyMode::Mentions);
        assert_eq!(updated.default_bot_id.as_deref(), Some("bot-b"));
        assert!(updated.allow_peer_mentions);

        let cleared = backend
            .update_group(
                &gid,
                UpdateGroupRequest {
                    default_bot_id: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(cleared.default_bot_id.is_none());

        let removed = backend.remove_member(&gid, "bot-c").unwrap();
        assert_eq!(removed.members.len(), 2);

        // Persisted across a fresh backend over the same data dir.
        let reopened = GroupsBackend::open_store(&dir);
        let persisted = reopened.list_groups().unwrap();
        assert_eq!(persisted.len(), 1);
        assert_eq!(persisted[0].name, "Core Release");
        assert_eq!(persisted[0].members.len(), 2);

        reopened.delete_group(&gid, true).unwrap();
        assert!(reopened.list_groups().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_backend_create_rejects_unknown_bot_and_invalid_default() {
        let dir = temp_dir("create-errors");
        write_bots(&dir, vec![fixture_bot("bot-a", "Alpha", "active")]);
        let backend = GroupsBackend::open_store(&dir);

        let err = backend
            .create_group(CreateGroupRequest {
                name: "Bad".into(),
                reply_mode: Some(BotGroupReplyMode::All),
                default_bot_id: None,
                member_bot_ids: vec!["bot-missing".into()],
                allow_peer_mentions: None,
                group_md: None,
            })
            .unwrap_err();
        assert!(err.contains("bot not found: bot-missing"), "unexpected: {err}");

        let err = backend
            .create_group(CreateGroupRequest {
                name: "Bad Default".into(),
                reply_mode: Some(BotGroupReplyMode::Bot),
                default_bot_id: Some("bot-missing".into()),
                member_bot_ids: vec!["bot-a".into()],
                allow_peer_mentions: None,
                group_md: None,
            })
            .unwrap_err();
        assert!(
            err.contains("default bot not found: bot-missing"),
            "unexpected: {err}"
        );

        let err = backend
            .create_group(CreateGroupRequest {
                name: "   ".into(),
                reply_mode: None,
                default_bot_id: None,
                member_bot_ids: vec!["bot-a".into()],
                allow_peer_mentions: None,
                group_md: None,
            })
            .unwrap_err();
        assert!(err.contains("group name cannot be empty"), "unexpected: {err}");
        assert!(backend.list_groups().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_backend_send_persists_message_fails_turns_and_deduplicates() {
        let (dir, backend, gid) = seed_store("send");
        let before = backend.list_groups().unwrap()[0].revision;
        let sent = backend.send(&gid, "Hello team", Some("cid-1"), Some(before)).unwrap();
        assert!(!sent.deduplicated);
        assert!(!sent.dispatched);
        assert_eq!(sent.message.author, mt_plugin_groups::groups::BotGroupMessageAuthor::Owner);
        assert_eq!(sent.message.text, "Hello team");
        assert_eq!(sent.message.sequence, 1);
        assert_eq!(sent.turns.len(), 2);
        assert!(sent
            .turns
            .iter()
            .all(|t| t.state == BotGroupTurnState::Failed));

        // Idempotent retry returns the same persisted message.
        let dup = backend.send(&gid, "Hello team", Some("cid-1"), Some(before)).unwrap();
        assert!(dup.deduplicated);
        assert_eq!(dup.message.sequence, sent.message.sequence);
        assert_eq!(dup.message.id, sent.message.id);

        // Stale revision is rejected.
        let stale = backend.send(&gid, "Stale", None, Some(before + 99)).unwrap_err();
        assert!(stale.contains("revision conflict"), "unexpected: {stale}");

        // Message is really on disk and readable through paging.
        let page = backend.messages_page(&gid, None, Some(20)).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.messages[0].text, "Hello team");
        assert!(page.active_turns.is_empty());
        assert_eq!(page.turns.len(), 2);
        assert!(page.revision >= before);

        let empty = backend.send(&gid, "   ", None, None).unwrap_err();
        assert!(empty.contains("empty"), "unexpected: {empty}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_backend_mentions_routing_and_stop_semantics() {
        let (dir, backend, gid) = seed_store("routing");
        // Mentions mode: only explicitly mentioned active bots get turns.
        backend
            .update_group(
                &gid,
                UpdateGroupRequest {
                    reply_mode: Some(BotGroupReplyMode::Mentions),
                    ..Default::default()
                },
            )
            .unwrap();
        let sent = backend
            .send(&gid, "Please check @Beta and @Gamma", Some("cid-m"), None)
            .unwrap();
        assert_eq!(sent.turns.len(), 1, "paused Gamma must not get a turn");
        assert_eq!(sent.turns[0].bot_id, "bot-b");

        let stopped = backend.stop(&gid, None).unwrap();
        assert_eq!(stopped.group_id, gid);
        assert_eq!(stopped.stopped_through_sequence, sent.message.sequence);
        let group = backend.list_groups().unwrap().remove(0);
        assert_eq!(group.stopped_through_sequence, sent.message.sequence);
        assert_eq!(stopped.new_revision, group.revision);

        // Paused member is skipped in All mode too.
        backend
            .update_group(
                &gid,
                UpdateGroupRequest {
                    reply_mode: Some(BotGroupReplyMode::All),
                    ..Default::default()
                },
            )
            .unwrap();
        backend.add_member(&gid, "bot-c").unwrap();
        let sent = backend.send(&gid, "Everyone", None, None).unwrap();
        let bots: Vec<&str> = sent.turns.iter().map(|t| t.bot_id.as_str()).collect();
        assert_eq!(bots, vec!["bot-a", "bot-b"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_backend_messages_page_pagination_merges_across_pages() {
        let (dir, backend, gid) = seed_store("paging");
        for i in 1..=6 {
            backend
                .send(&gid, &format!("message {i}"), Some(&format!("cid-{i}")), None)
                .unwrap();
        }
        let latest = backend.messages_page(&gid, None, Some(4)).unwrap();
        assert_eq!(latest.total, 6);
        assert!(latest.has_more);
        assert_eq!(latest.messages.len(), 4);
        // Backend pages are newest-first.
        let seqs: Vec<u64> = latest.messages.iter().map(|m| m.sequence).collect();
        assert_eq!(seqs, vec![6, 5, 4, 3]);
        assert_eq!(latest.next_before_sequence, Some(3));

        let older = backend
            .messages_page(&gid, latest.next_before_sequence, Some(4))
            .unwrap();
        assert!(!older.has_more);
        let old_seqs: Vec<u64> = older.messages.iter().map(|m| m.sequence).collect();
        assert_eq!(old_seqs, vec![2, 1]);
        assert_eq!(older.next_before_sequence, None);

        let merged = crate::model::merge_group_messages(&latest.messages, &older.messages);
        let merged_seqs: Vec<u64> = merged.iter().map(|m| m.sequence).collect();
        assert_eq!(merged_seqs, vec![1, 2, 3, 4, 5, 6]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_backend_group_md_and_artifacts_round_trip() {
        let (dir, backend, gid) = seed_store("files");
        let md = backend.read_group_md(&gid).unwrap();
        assert!(md.contains("Release Crew"));
        backend
            .write_group_md(&gid, "# Updated\nShip tests.\n")
            .unwrap();
        assert_eq!(
            backend.read_group_md(&gid).unwrap(),
            "# Updated\nShip tests.\n"
        );

        let entry = backend
            .write_artifact(&gid, "reports/summary.md", "All green\n")
            .unwrap();
        assert_eq!(entry.rel_path, "reports/summary.md");
        assert!(!entry.is_dir);

        let root = backend.list_artifacts(&gid, None).unwrap();
        assert_eq!(root.len(), 1);
        assert!(root[0].is_dir);
        assert_eq!(root[0].name, "reports");

        let sub = backend.list_artifacts(&gid, Some("reports")).unwrap();
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0].rel_path, "reports/summary.md");

        let content = backend.read_artifact(&gid, "reports/summary.md").unwrap();
        assert_eq!(content.content.as_deref(), Some("All green\n"));
        assert!(!content.binary);

        assert!(backend.read_artifact(&gid, "../GROUP.md").is_err());
        assert!(backend.write_artifact(&gid, "../../escape.txt", "no").is_err());
        assert!(backend.list_artifacts(&gid, Some("..")).is_err());

        backend.delete_artifact(&gid, "reports/summary.md").unwrap();
        assert!(backend
            .list_artifacts(&gid, Some("reports"))
            .unwrap()
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_backend_missing_group_errors_are_reported() {
        let dir = temp_dir("missing");
        let backend = GroupsBackend::open_store(&dir);
        assert!(backend.list_groups().unwrap().is_empty());
        assert!(backend
            .messages_page("grp-missing", None, None)
            .unwrap_err()
            .contains("not found"));
        assert!(backend.send("grp-missing", "hi", None, None).is_err());
        assert!(backend.read_group_md("grp-missing").is_err());
        assert!(backend.stop("grp-missing", None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    struct EchoRunner;

    impl AutomationRunner for EchoRunner {
        fn execute(&self, req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
            Ok(AutomationExecResult {
                reply_text: format!("{}: ack", req.bot.name),
                session_id: Some(req.run_session_id),
                activity: Vec::new(),
                has_transcript: false,
            })
        }
    }

    fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut pred: F) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        pred()
    }

    #[test]
    fn dispatch_backend_with_bots_service_runs_turns_and_returns_replies() {
        let dir = temp_dir("dispatch");
        let bots_svc = BotsService::new_for_test(dir.clone(), Arc::new(EchoRunner));
        let alpha = bots_svc
            .create_bot(BotCreateInput {
                name: "Alpha".into(),
                ..Default::default()
            })
            .unwrap();
        let beta = bots_svc
            .create_bot(BotCreateInput {
                name: "Beta".into(),
                ..Default::default()
            })
            .unwrap();
        let backend = GroupsBackend::with_bots_service(&dir, Arc::clone(&bots_svc));
        assert_eq!(backend.mode(), BackendMode::Dispatch);
        assert_eq!(backend.list_bots().len(), 2);

        let created = backend
            .create_group(CreateGroupRequest {
                name: "Triage".into(),
                reply_mode: Some(BotGroupReplyMode::Bot),
                default_bot_id: Some(alpha.id.clone()),
                member_bot_ids: vec![alpha.id.clone(), beta.id.clone()],
                allow_peer_mentions: Some(false),
                group_md: Some("# Triage\nStay concise.\n".into()),
            })
            .unwrap();
        assert_eq!(created.members.len(), 2);

        let sent = backend
            .send(&created.id, "Please investigate", Some("cid-live"), None)
            .unwrap();
        assert!(!sent.deduplicated);
        assert!(sent.dispatched);
        assert_eq!(sent.turns.len(), 1);
        assert_eq!(sent.turns[0].bot_id, alpha.id);

        let settled = wait_until(Duration::from_secs(5), || {
            let page = backend
                .messages_page(&created.id, None, Some(20))
                .unwrap();
            page.total >= 2 && page.active_turns.is_empty()
        });
        assert!(settled, "group turn did not settle in time");
        let page = backend
            .messages_page(&created.id, None, Some(20))
            .unwrap();
        assert_eq!(page.total, 2);
        let reply = page
            .messages
            .iter()
            .find(|m| m.author == mt_plugin_groups::groups::BotGroupMessageAuthor::Bot)
            .expect("bot reply message");
        assert_eq!(reply.text, "Alpha: ack");
        assert_eq!(reply.bot_id.as_deref(), Some(alpha.id.as_str()));

        // Stop after a settled round still bumps revision and marks stopped-through.
        let stopped = backend.stop(&created.id, None).unwrap();
        assert_eq!(stopped.stopped_through_sequence, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_prefers_global_service_and_open_store_when_absent() {
        let dir = temp_dir("open");
        // Without global init, `open` falls back to StoreOnly.
        let backend = GroupsBackend::open(&dir);
        assert_eq!(backend.mode(), BackendMode::StoreOnly);
        assert_eq!(backend.data_dir(), dir.as_path());
        assert_eq!(BackendMode::Dispatch.label(), "Live dispatch");
        assert!(BackendMode::StoreOnly.label().contains("dispatch unavailable"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
