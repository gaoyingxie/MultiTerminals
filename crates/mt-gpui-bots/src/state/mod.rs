//! Headless Bots UI state: snapshot cache, selection/tabs, projections, and action builders.

mod outcome;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use mt_plugin_bots::home_fs::{BotHomeEntry, BotHomeFileContent};
use mt_plugin_bots::import_sources::{DiscoveredExternalBot, ExternalBotApp};
use mt_plugin_bots::mcp_tools::{BotMcpServerSummary, LocalMcpServerCandidate, McpConnectivityResult};
use mt_plugin_bots::observability::{BotAttachmentsGcResult, BotObservabilitySummary, BotTranscriptSearchResponse};
use mt_plugin_bots::skills_manage::{BotSkillContent, BotSkillScope, BotSkillSummary, BotSkillSyncSummary, BotSkillUpsertInput};
use mt_plugin_bots::types::{
    BotAccentColor, BotAgent, BotArchiveExportResult, BotArchiveInspectResult, BotArchiveScanResult,
    BotAutomation, BotAutomationCreateInput, BotAutomationProgressEvent, BotAutomationRun,
    BotAutomationRunStatus, BotCreateInput, BotItem, BotItemCreateInput, BotItemPriority,
    BotItemStatus, BotItemUpdateInput, BotLinkedProject, BotPrStatus, BotProfileFiles, BotRecord,
    BotScheduleKind, BotSessionRecord, BotSnapshot, BotStatus, BotTrigger, BotTriggerEvaluateResult,
    BotTriggerKind, BotWakeEvent,
};
use mt_plugin_bots::workspaces::Purposes;
use mt_plugin_bots::BotsService;

use crate::actions::{execute_action, BotsAction};
use crate::events::{BotChatPersona, BotThreadContext, BotThreadNotice, BotsViewEvent, ThreadActivity};
use crate::forms::{
    ArchiveExportDraft, AutomationDraft, BotWorker, CreateBotDraft, DeleteBotModal, HandoffDraft,
    ItemEditDraft, ItemLinkDraft, LookAroundState, RunTranscriptState, TakeoverDraft,
};
use crate::model::{
    count_needs_you, count_skills_by_scope, describe_run_trigger, diff_profile_draft,
    diff_purpose_drafts, extract_soul_description, filter_bot_items, filter_bot_triggers,
    format_cost_usd, format_duration_ms, format_success_rate, format_token_count, is_item_snoozed,
    resolve_thread_runtime, run_status_label, runs_for_bot, select_observability_totals,
    sort_bot_automations, sort_bot_sessions, validate_bot_name, validate_bot_trigger_draft,
    validate_mcp_form, validate_schedule_input, validate_skill_slug, BotItemFilter, BotTriggerDraft,
    BotTriggerFilter, McpFormDraft, ProfileDraft, PurposeDrafts, SkillScopeCounts,
};
use crate::projection::{BotThreadProjection, filter_non_cancelled_workers, project_active_workers, project_open_items};

pub use crate::navigation::BotClickTarget;
pub use crate::projection::is_history_session;

fn sanitize_cancelled_task_sessions(snapshot: &mut BotSnapshot) {
    for bot in &mut snapshot.bots {
        if !bot.sessions.iter().any(BotSessionRecord::is_cancelled_task) { continue; }
        bot.sessions.retain(|s| !s.is_cancelled_task());
        let active_ok = bot.active_session_id.as_deref().is_some_and(|aid| {
            bot.sessions.iter().any(|s| !s.archived && (s.id == aid || s.session_id == aid))
        });
        if !active_ok {
            let hidden_completed = |s: &BotSessionRecord| {
                s.source == mt_plugin_bots::types::BotSessionSource::Task
                    && s.worker_status.as_deref().is_some_and(|st| {
                        matches!(st.trim().to_ascii_lowercase().as_str(), "completed" | "done")
                    })
            };
            bot.active_session_id = bot.main_session_id_resolved().map(str::to_string)
                .or_else(|| bot.sessions.iter().rev().find(|s| !s.archived && !hidden_completed(s)).map(|s| s.id.clone()))
                .or_else(|| bot.sessions.first().map(|s| s.id.clone()));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RightTab { Profile, Memory, Tasks, Runs, Mcp, Skills, Triggers, Observability }

impl RightTab {
    pub const ALL: [RightTab; 8] = [
        Self::Profile, Self::Memory, Self::Tasks, Self::Runs, Self::Mcp, Self::Skills, Self::Triggers, Self::Observability,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Profile => "Profile", Self::Memory => "Memory", Self::Tasks => "Tasks", Self::Runs => "Runs",
            Self::Mcp => "MCP", Self::Skills => "Skills", Self::Triggers => "Triggers", Self::Observability => "Stats",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotWorkspaceTab { Chat, Items, Automations, Profile }

impl BotWorkspaceTab {
    pub const ALL: [BotWorkspaceTab; 4] = [Self::Chat, Self::Items, Self::Automations, Self::Profile];
    pub fn label(self) -> &'static str {
        match self { Self::Chat => "Chat", Self::Items => "Items", Self::Automations => "Automations", Self::Profile => "Profile" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileSection { Overview, Skills, Mcp }

impl ProfileSection {
    pub const ALL: [ProfileSection; 3] = [Self::Overview, Self::Skills, Self::Mcp];
    pub fn label(self) -> &'static str {
        match self { Self::Overview => "Overview", Self::Skills => "Skills", Self::Mcp => "MCP" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RightPanelCardKey { Needs, Working, Automations, Recent, Workspace }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RightPanelCardVisibility {
    pub show_needs: bool,
    pub needs_count: usize,
    pub active_workers_count: usize,
    pub open_items_count: usize,
    pub working_title: &'static str,
    pub automations_count: usize,
    pub suggestions_count: usize,
    pub runs_count: usize,
    pub show_recent: bool,
    pub recent_title: &'static str,
    pub linked_projects_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotHistoryEntry {
    pub thread_id: String,
    pub title: String,
    pub meta: String,
    pub updated_at: u64,
    pub archived: bool,
}

#[derive(Debug, Clone)]
pub struct ProfileBundle {
    pub files: BotProfileFiles,
    pub purposes: Purposes,
    pub draft: ProfileDraft,
    pub purpose_drafts: PurposeDrafts,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemDraft {
    pub title: String,
    pub description: String,
    pub priority: Option<BotItemPriority>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillFormDraft {
    pub slug: String,
    pub display_name: String,
    pub description: String,
    pub markdown: String,
}

#[derive(Debug, Clone, Default)]
pub struct ImportState {
    pub open: bool,
    pub discovered: Vec<DiscoveredExternalBot>,
    pub archive_path: String,
    pub name_override: String,
    pub import_memory: bool,
    pub archive_inspect: Option<BotArchiveInspectResult>,
    pub archive_scan: Option<BotArchiveScanResult>,
}

#[derive(Debug, Clone)]
pub struct BotsUiState {
    pub snapshot: BotSnapshot,
    pub selected_bot_id: Option<String>,
    pub right_tab: RightTab,
    pub item_filter: BotItemFilter,
    pub trigger_query: String,
    pub observability_days: u32,
    pub profile: Option<ProfileBundle>,
    pub mcp_servers: Vec<BotMcpServerSummary>,
    pub mcp_test: Option<McpConnectivityResult>,
    pub skills: Vec<BotSkillSummary>,
    pub skill_sync: Option<BotSkillSyncSummary>,
    pub observability: Option<BotObservabilitySummary>,
    pub transcript_search: Option<BotTranscriptSearchResponse>,
    pub gc_result: Option<BotAttachmentsGcResult>,
    pub trigger_eval: Option<BotTriggerEvaluateResult>,
    pub import: ImportState,
    pub loading: usize,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub selected_item_id: Option<String>,
    pub mcp_form: McpFormDraft,
    pub trigger_form: BotTriggerDraft,
    pub skill_form: SkillFormDraft,
    pub item_draft: ItemDraft,
    pub memory_draft: String,
    pub answer_draft: String,
    pub events_out: Vec<BotsViewEvent>,
    pub thread_notices: Vec<BotThreadNotice>,
    pub pending_wakes: Vec<BotWakeEvent>,
    pub thread_activity: BTreeMap<String, ThreadActivity>,
    pub automation_progress: Vec<BotAutomationProgressEvent>,
    pub seen_snapshot: bool,
    pub known_needs_you: HashSet<String>,
    pub workspaces_dirty: bool,
    pub workers: Vec<BotWorker>,
    pub create_open: bool,
    pub create_draft: CreateBotDraft,
    pub known_projects: Vec<BotLinkedProject>,
    pub available_agents: Vec<BotAgent>,
    pub model_catalogs: HashMap<BotAgent, Vec<mt_gpui_chat::model::types::ModelChoice>>, pub model_catalog_loading: HashSet<BotAgent>, pub profile_avatar_open: bool,
    pub create_avatar_status: Option<String>,
    pub create_avatar_error: bool,
    pub create_avatar_undo: Option<String>,
    pub edit_open: bool,
    pub edit_draft: ProfileDraft,
    pub edit_avatar_status: Option<String>,
    pub edit_avatar_error: bool,
    pub edit_avatar_undo: Option<String>,
    pub delete_modal: Option<DeleteBotModal>,
    pub home_files: Vec<BotHomeEntry>,
    pub home_selected: Option<String>,
    pub home_file: Option<BotHomeFileContent>,
    pub home_draft: String,
    pub home_dirty: bool,
    pub home_status: Option<String>,
    pub item_edit: ItemEditDraft,
    pub item_link: ItemLinkDraft,
    pub item_pages: BTreeMap<String, usize>,
    pub item_pr_status: BTreeMap<String, Option<BotPrStatus>>,
    pub answer_hold: bool,
    pub answer_attachments: String,
    pub automation_draft: AutomationDraft,
    pub automation_template_scope: String,
    pub run_transcript: Option<RunTranscriptState>,
    pub look_around: LookAroundState,
    pub handoff: HandoffDraft,
    pub handoff_collapsed: bool,
    pub trigger_edit_id: Option<String>,
    pub archive_export: ArchiveExportDraft,
    pub export_scan: Option<BotArchiveScanResult>,
    pub export_result: Option<BotArchiveExportResult>,
    pub export_open: bool,
    pub takeover: Option<TakeoverDraft>,
    pub obs_bot_filter: Option<String>,
    pub inspector_open: bool,
    pub inspector_narrow_open: bool,
    pub center_ops_open: bool,
    pub mcp_discover: Vec<LocalMcpServerCandidate>,
    pub mcp_import_raw: String,
    pub mcp_remove_secret_keys: Vec<String>,
    pub skill_scope: Option<BotSkillScope>,
    pub skill_search: String,
    pub skill_viewer: Option<BotSkillContent>,
    pub skill_copy_target_bot: String,
    pub skill_copy_target_slug: String,
    pub new_note_name: String,
    pub workspace_tab: BotWorkspaceTab,
    pub profile_section: ProfileSection,
    pub right_panel_collapsed: HashSet<RightPanelCardKey>,
    pub insights_open: bool,
    /// Completed/failed history threads the owner has opened: they stay in the
    /// sidebar and title-bar strip (like any other tab) until closed, instead
    /// of vanishing whenever the active tab changes.
    pub opened_history_threads: HashSet<String>,
    soul_cache: Arc<Mutex<HashMap<String, Option<String>>>>,
}

/// Upper bound on cached bot SOUL.md entries (per-bot keying, bounded memory).
pub const SOUL_CACHE_MAX: usize = 64;

fn poison_free_lock<'a, T>(m: &'a Mutex<T>) -> std::sync::MutexGuard<'a, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl BotsUiState {
    fn clear_bot_cache(&mut self) {
        self.profile = None;
        self.mcp_servers.clear();
        self.mcp_test = None;
        self.skills.clear();
        self.trigger_eval = None;
        self.selected_item_id = None;
        self.profile_avatar_open = false;
    }

    pub fn chat_slot_visible(&self, active_bot_id: Option<&str>) -> bool {
        self.workspace_tab == BotWorkspaceTab::Chat
            && !self.center_ops_open
            && active_bot_id.is_some()
            && self.selected_bot_id.as_deref() == active_bot_id
    }

    pub fn close_any_modal(&mut self) -> bool {
        if self.create_open { self.create_open = false; }
        else if self.edit_open { self.edit_open = false; }
        else if self.delete_modal.is_some() { self.delete_modal = None; }
        else if self.import.open { self.import.open = false; }
        else if self.export_open { self.export_open = false; }
        else if self.takeover.is_some() { self.takeover = None; }
        else if self.run_transcript.is_some() { self.run_transcript = None; }
        else if self.insights_open { self.insights_open = false; }
        else { return false; }
        true
    }

    pub fn new(mut snapshot: BotSnapshot) -> Self {
        sanitize_cancelled_task_sessions(&mut snapshot);
        let selected_bot = snapshot.bots.first().cloned();
        let selected_bot_id = selected_bot.as_ref().map(|b| b.id.clone());
        let mut state = Self {
            snapshot, selected_bot_id, right_tab: RightTab::Profile,
            item_filter: BotItemFilter::All, trigger_query: String::new(), observability_days: 30,
            profile: None, mcp_servers: Vec::new(), mcp_test: None, skills: Vec::new(),
            skill_sync: None, observability: None, transcript_search: None, gc_result: None,
            trigger_eval: None, import: ImportState::default(), loading: 0, error: None,
            notice: None, selected_item_id: None, mcp_form: McpFormDraft::default(),
            trigger_form: BotTriggerDraft::default(), skill_form: SkillFormDraft::default(),
            item_draft: ItemDraft::default(), memory_draft: String::new(), answer_draft: String::new(),
            events_out: Vec::new(), thread_notices: Vec::new(), pending_wakes: Vec::new(),
            thread_activity: BTreeMap::new(), automation_progress: Vec::new(), seen_snapshot: false,
            known_needs_you: HashSet::new(), workspaces_dirty: false, workers: Vec::new(),
            create_open: false, create_draft: CreateBotDraft::default(), known_projects: Vec::new(),
            available_agents: vec![BotAgent::Pi, BotAgent::Claude, BotAgent::Codex],
            model_catalogs: HashMap::new(), model_catalog_loading: HashSet::new(), profile_avatar_open: false,
            create_avatar_status: None, create_avatar_error: false, create_avatar_undo: None,
            edit_open: false,
            edit_draft: ProfileDraft {
                name: String::new(), role: String::new(), accent_color: BotAccentColor::Blue,
                agent: BotAgent::Pi, model: String::new(), provider: String::new(),
                effort: String::new(), permission: String::new(),
            },
            edit_avatar_status: None, edit_avatar_error: false, edit_avatar_undo: None,
            delete_modal: None, home_files: Vec::new(), home_selected: None, home_file: None,
            home_draft: String::new(), home_dirty: false, home_status: None,
            item_edit: ItemEditDraft::default(), item_link: ItemLinkDraft::default(),
            item_pages: BTreeMap::new(), item_pr_status: BTreeMap::new(), answer_hold: false,
            answer_attachments: String::new(),
            automation_draft: AutomationDraft::new_for_bot(selected_bot.as_ref()),
            automation_template_scope: "recommended".into(), run_transcript: None,
            look_around: LookAroundState::default(), handoff: HandoffDraft::default(),
            handoff_collapsed: false, trigger_edit_id: None,
            archive_export: ArchiveExportDraft::default(), export_scan: None, export_result: None,
            export_open: false, takeover: None, obs_bot_filter: None,
            inspector_open: true, inspector_narrow_open: false, center_ops_open: false,
            mcp_discover: Vec::new(), mcp_import_raw: String::new(), mcp_remove_secret_keys: Vec::new(),
            skill_scope: None, skill_search: String::new(), skill_viewer: None,
            skill_copy_target_bot: String::new(), skill_copy_target_slug: String::new(),
            new_note_name: String::new(), workspace_tab: BotWorkspaceTab::Chat,
            profile_section: ProfileSection::Overview,
            right_panel_collapsed: HashSet::new(), insights_open: false,
            opened_history_threads: HashSet::new(),
            soul_cache: Arc::new(Mutex::new(HashMap::new())),
        };
        state.remember_opened_active_threads(0);
        state
    }

    /// Keep track of history threads the owner opened. A thread that is the
    /// active session or was opened while active stays in the sidebar/tab
    /// strip until it is closed, so switching tabs never makes a tab vanish
    /// and closing a new tab never resurrects a hidden one.
    fn remember_opened_active_threads(&mut self, now_ms: u64) {
        let live: HashSet<String> = self
            .snapshot
            .bots
            .iter()
            .flat_map(|b| b.sessions.iter().filter(|s| !s.archived).map(|s| s.id.clone()))
            .collect();
        self.opened_history_threads.retain(|id| live.contains(id));
        let active_hidden: Vec<String> = self
            .snapshot
            .bots
            .iter()
            .filter_map(|bot| {
                let proj = BotThreadProjection::for_bot(self, &bot.id, now_ms)?;
                let active = proj.active_thread()?;
                (active.hidden_by_default && !active.session.archived)
                    .then(|| active.session.id.clone())
            })
            .collect();
        self.opened_history_threads.extend(active_hidden);
    }

    pub fn selected_bot(&self) -> Option<&BotRecord> {
        self.selected_bot_id.as_deref().and_then(|id| self.snapshot.bots.iter().find(|b| b.id == id))
    }

    pub fn visible_bots(&self) -> Vec<BotRecord> {
        let mut out: Vec<BotRecord> = self.snapshot.bots.clone();
        out.sort_by(|a, b| {
            (b.status == BotStatus::Active).cmp(&(a.status == BotStatus::Active))
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    pub fn select_bot(&mut self, bot_id: &str) -> bool {
        if self.selected_bot_id.as_deref() == Some(bot_id) || !self.snapshot.bots.iter().any(|b| b.id == bot_id) {
            return false;
        }
        self.selected_bot_id = Some(bot_id.to_string());
        self.clear_bot_cache();
        self.error = None;
        self.notice = None;
        true
    }

    pub fn select_created_bot(&mut self, bot_id: &str) {
        if self.selected_bot_id.as_deref() != Some(bot_id) {
            self.selected_bot_id = Some(bot_id.to_string());
            self.clear_bot_cache();
        }
    }

    pub fn select_tab(&mut self, tab: RightTab) { self.right_tab = tab; }
    pub fn select_workspace_tab(&mut self, tab: BotWorkspaceTab) { self.workspace_tab = tab; self.center_ops_open = false; }
    pub fn select_profile_section(&mut self, section: ProfileSection) { self.profile_section = section; }
    pub fn toggle_profile_avatar_popover(&mut self) { self.profile_avatar_open = !self.profile_avatar_open; } pub fn close_profile_avatar_popover(&mut self) -> bool { std::mem::take(&mut self.profile_avatar_open) }
    pub fn toggle_right_panel_card(&mut self, card: RightPanelCardKey) {
        if !self.right_panel_collapsed.remove(&card) { self.right_panel_collapsed.insert(card); }
    }
    pub fn is_right_panel_card_collapsed(&self, card: RightPanelCardKey) -> bool { self.right_panel_collapsed.contains(&card) }
    pub fn open_insights_modal(&mut self, bot_id: Option<String>) { self.insights_open = true; self.obs_bot_filter = bot_id; }
    pub fn close_insights_modal(&mut self) { self.insights_open = false; }
    pub fn set_item_filter(&mut self, filter: BotItemFilter) { self.item_filter = filter; }
    pub fn workspace_tab_badge(&self, tab: BotWorkspaceTab, bot_id: &str, now_ms: u64) -> Option<(usize, bool)> {
        match tab {
            BotWorkspaceTab::Items => {
                let needs = self.needs_you_count(Some(bot_id), now_ms);
                if needs > 0 { return Some((needs, true)); }
                let s = self.open_suggestions(bot_id).len();
                (s > 0).then_some((s, false))
            }
            BotWorkspaceTab::Automations => {
                let n = self.snapshot.automations.iter().filter(|a| a.bot_id == bot_id && a.enabled).count();
                (n > 0).then_some((n, false))
            }
            BotWorkspaceTab::Chat | BotWorkspaceTab::Profile => None,
        }
    }

    pub fn bot_projection(&self, bot_id: &str, now_ms: u64) -> Option<BotThreadProjection> {
        BotThreadProjection::for_bot(self, bot_id, now_ms)
    }
    pub fn selected_bot_projection(&self, now_ms: u64) -> Option<BotThreadProjection> {
        self.bot_projection(self.selected_bot_id.as_deref()?, now_ms)
    }
    pub fn active_workers_for_bot(&self, bot_id: &str) -> Vec<BotWorker> {
        project_active_workers(&filter_non_cancelled_workers(&self.workers, bot_id))
    }
    pub fn open_items_for_bot(&self, bot_id: &str, active_workers: &[BotWorker], now_ms: u64) -> Vec<BotItem> {
        project_open_items(&self.snapshot.items, bot_id, active_workers, now_ms)
    }

    pub fn right_panel_card_visibility(&self, bot_id: &str, now_ms: u64) -> RightPanelCardVisibility {
        let needs_count = self.needs_you_count(Some(bot_id), now_ms);
        let working = self.bot_projection(bot_id, now_ms).map(|p| p.working_on).unwrap_or_default();
        let active_workers_count = working.active_workers.len();
        let open_items_count = working.open_items.len();
        let automations_count = self.snapshot.automations.iter().filter(|a| a.bot_id == bot_id).count();
        let suggestions_count = self.open_suggestions(bot_id).len();
        let runs_count = runs_for_bot(&self.snapshot.runs, bot_id).len();
        let linked_projects_count = self.snapshot.bots.iter().find(|b| b.id == bot_id).map(|b| b.linked_projects.len()).unwrap_or(0);
        RightPanelCardVisibility {
            show_needs: needs_count > 0, needs_count, active_workers_count, open_items_count,
            working_title: if active_workers_count > 0 { "Working on" } else { "Open items" },
            automations_count, suggestions_count, runs_count,
            show_recent: suggestions_count > 0 || runs_count > 0,
            recent_title: if suggestions_count > 0 { "Up next & Recent" } else { "Recent runs" },
            linked_projects_count,
        }
    }

    pub fn bot_history_entries(&self, bot_id: &str, now_ms: u64) -> Vec<BotHistoryEntry> {
        let Some(bot) = self.snapshot.bots.iter().find(|b| b.id == bot_id) else { return Vec::new(); };
        let mut entries: Vec<BotHistoryEntry> = BotThreadProjection::for_bot(self, bot_id, now_ms)
            .map(|p| p.all_visible)
            .unwrap_or_default()
            .into_iter()
            .map(|thread| BotHistoryEntry {
                thread_id: thread.session.id.clone(),
                title: thread.display_title,
                meta: format!(
                    "{} · {}",
                    crate::thread_tab::session_role_badge(bot, &thread.session),
                    crate::workspace_bar::agent_display_name(thread.session.agent)
                ),
                updated_at: thread.session.updated_at,
                archived: thread.session.archived,
            })
            .collect();
        entries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.thread_id.cmp(&b.thread_id)));
        entries
    }
    pub fn apply_snapshot(&mut self, snapshot: BotSnapshot) -> bool {
        self.apply_snapshot_at(snapshot, mt_plugin_bots::now_ms())
    }

    pub fn apply_snapshot_at(&mut self, mut snapshot: BotSnapshot, now_ms: u64) -> bool {
        sanitize_cancelled_task_sessions(&mut snapshot);
        let closed_threads: Vec<String> = self.snapshot.bots.iter().flat_map(|old_bot| {
            let new_bot = snapshot.bots.iter().find(|b| b.id == old_bot.id);
            old_bot.sessions.iter().filter_map(move |old_s| {
                if old_s.is_cancelled_task() { return None; }
                let next = new_bot.and_then(|b| b.sessions.iter().find(|s| s.id == old_s.id || s.session_id == old_s.session_id));
                let gone_or_archived = next.is_none() || (!old_s.archived && next.is_some_and(|s| s.archived));
                gone_or_archived.then(|| old_s.id.clone())
            })
        }).collect();
        let mut reopen = Vec::new();
        for old in &self.snapshot.bots {
            let Some(new) = snapshot.bots.iter().find(|b| b.id == old.id) else { continue };
            let (old_main, new_main) = match (old.main_session_id_resolved(), new.main_session_id_resolved()) { (Some(o), Some(n)) if o != n => (o, n), _ => continue };
            let old_active = old.active_session_id.as_deref().and_then(|aid| old.sessions.iter().find(|s| !s.archived && (s.id == aid || s.session_id == aid))).map(|s| s.id.as_str()).unwrap_or(old_main);
            let new_active = new.active_session_id.as_deref().and_then(|aid| new.sessions.iter().find(|s| !s.archived && (s.id == aid || s.session_id == aid))).map(|s| s.id.as_str()).unwrap_or(new_main);
            if old_active == old_main && new_active == new_main { reopen.push((new.id.clone(), new_main.to_string())); }
        }
        for session_id in closed_threads {
            if !self.events_out.iter().any(|ev| matches!(ev, BotsViewEvent::CloseBotChat { session_id: e } if e == &session_id)) {
                self.events_out.push(BotsViewEvent::CloseBotChat { session_id });
            }
        }
        for (bot_id, session_id) in reopen {
            if !self.events_out.iter().any(|ev| matches!(ev, BotsViewEvent::OpenBotChat { bot_id: b, session_id: s } if b == &bot_id && s == &session_id)) {
                self.events_out.push(BotsViewEvent::OpenBotChat { bot_id, session_id });
            }
        }
        let old = self.selected_bot_id.clone();
        if !old.as_deref().is_some_and(|id| snapshot.bots.iter().any(|b| b.id == id)) {
            self.selected_bot_id = snapshot.bots.first().map(|b| b.id.clone());
            self.clear_bot_cache();
        }
        let old_homes: HashMap<String, String> = self.snapshot.bots.iter()
            .map(|b| (b.id.clone(), b.home_path.clone()))
            .collect();
        {
            let mut cache = poison_free_lock(&self.soul_cache);
            cache.retain(|bot_id, _| {
                snapshot.bots.iter().any(|b| {
                    b.id == *bot_id && old_homes.get(bot_id) == Some(&b.home_path)
                })
            });
        }
        self.snapshot = snapshot;
        self.remember_opened_active_threads(now_ms);
        let known: HashSet<String> = self.snapshot.items.iter()
            .filter(|i| i.status == BotItemStatus::NeedsYou && !is_item_snoozed(i, now_ms))
            .map(|i| i.id.clone()).collect();
        if self.seen_snapshot {
            self.events_out.extend(crate::forms::detect_new_needs_you(self, &self.known_needs_you, now_ms));
        }
        self.known_needs_you = known;
        self.seen_snapshot = true;
        if let Some(id) = self.selected_item_id.as_deref() {
            if !self.snapshot.items.iter().any(|i| i.id == id) { self.selected_item_id = None; }
        }
        old != self.selected_bot_id
    }

    pub fn bot_items_for(&self, bot_id: &str, filter: BotItemFilter, now_ms: u64) -> Vec<BotItem> {
        filter_bot_items(&self.snapshot.items, bot_id, filter, now_ms)
    }
    pub fn bot_items(&self, now_ms: u64) -> Vec<BotItem> {
        self.selected_bot_id.as_deref().map(|id| self.bot_items_for(id, self.item_filter, now_ms)).unwrap_or_default()
    }
    pub fn bot_runs(&self) -> Vec<BotAutomationRun> {
        self.selected_bot_id.as_deref().map(|id| runs_for_bot(&self.snapshot.runs, id)).unwrap_or_default()
    }
    pub fn bot_automations(&self) -> Vec<BotAutomation> {
        let Some(id) = self.selected_bot_id.as_deref() else { return Vec::new(); };
        let list: Vec<BotAutomation> = self.snapshot.automations.iter().filter(|a| a.bot_id == id).cloned().collect();
        sort_bot_automations(&list)
    }
    pub fn bot_sessions(&self) -> Vec<BotSessionRecord> {
        let Some(bot) = self.selected_bot() else { return Vec::new(); };
        let proj = BotThreadProjection::from_parts(
            bot,
            &self.workers,
            &self.snapshot.items,
            &self.thread_activity,
            0,
            &self.opened_history_threads,
        );
        let vis: HashSet<&str> = proj.all_visible.iter().map(|t| t.session.id.as_str()).collect();
        sort_bot_sessions(&bot.sessions).into_iter().filter(|s| vis.contains(s.id.as_str())).collect()
    }
    pub fn bot_tab_sessions(&self) -> Vec<BotSessionRecord> {
        self.selected_bot_projection(0).map(|p| p.tab_threads.into_iter().map(|t| t.session).collect()).unwrap_or_default()
    }
    pub fn bot_triggers(&self) -> Vec<BotTrigger> {
        filter_bot_triggers(&self.snapshot.triggers, &BotTriggerFilter {
            bot_id: self.selected_bot_id.clone(), kind: None, enabled_only: false, query: self.trigger_query.clone(),
        })
    }
    pub fn needs_you_count(&self, bot_id: Option<&str>, now_ms: u64) -> usize { count_needs_you(&self.snapshot.items, bot_id, now_ms) }
    pub fn skill_counts(&self) -> SkillScopeCounts { count_skills_by_scope(&self.skills) }

    pub fn observability_headline(&self) -> Option<String> {
        let t = select_observability_totals(self.observability.as_ref()?, self.observability_days);
        Some(format!("{} runs · {} · {} · {}", t.runs_count, format_cost_usd(t.cost_usd), format_token_count(t.total_tokens), format_success_rate(t.success_rate, Some(t.runs_count))))
    }

    pub fn profile_save_actions(&self) -> Result<Vec<BotsAction>, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        let bundle = self.profile.as_ref().ok_or("Profile is still loading.")?;
        let update = diff_profile_draft(bot, &bundle.draft)?;
        let purposes = diff_purpose_drafts(&bundle.purposes, &bundle.purpose_drafts);
        if update.is_none() && purposes.is_empty() { return Err("No profile changes to save.".into()); }
        Ok(vec![BotsAction::SaveProfile { bot_id: bot.id.clone(), update, purposes }])
    }

    pub fn memory_append_action(&self, text: &str) -> Result<BotsAction, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        let trimmed = text.trim();
        if trimmed.is_empty() { return Err("Memory note cannot be empty.".into()); }
        Ok(BotsAction::AppendMemory { bot_id: bot.id.clone(), text: trimmed.into() })
    }

    pub fn undo_memory_snapshot_action(&self, snapshot_id: &str) -> Result<BotsAction, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        self.undo_memory_snapshot_action_with_bot(&bot.id, snapshot_id)
    }

    pub fn undo_memory_snapshot_action_with_bot(&self, bot_id: &str, snapshot_id: &str) -> Result<BotsAction, String> {
        if !self.snapshot.bots.iter().any(|b| b.id == bot_id) { return Err(format!("bot not found: {bot_id}")); }
        if snapshot_id.trim().is_empty() { return Err("Memory snapshot id is required.".into()); }
        Ok(BotsAction::UndoMemorySnapshot { bot_id: bot_id.to_string(), snapshot_id: snapshot_id.to_string() })
    }

    pub fn item_create_action(&self, title: &str, description: &str, priority: Option<BotItemPriority>) -> Result<BotsAction, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        let title = title.trim();
        if title.is_empty() { return Err("Task title is required.".into()); }
        let desc = description.trim();
        Ok(BotsAction::CreateItem(BotItemCreateInput {
            bot_id: bot.id.clone(), session_id: None, title: title.into(),
            description: (!desc.is_empty()).then(|| desc.into()), status: Some(BotItemStatus::Planned),
            priority, question: None, artifacts: None, kind: None, attachments: None,
        }))
    }

    pub fn item_answer_action(&self, item_id: &str, answer: &str) -> Result<BotsAction, String> {
        self.item_answer_action_full(item_id, answer, false, "")
    }

    pub fn item_status_action(&self, item_id: &str, status: BotItemStatus) -> BotsAction {
        BotsAction::UpdateItem(BotItemUpdateInput { id: item_id.into(), status: Some(status), ..Default::default() })
    }

    pub fn mcp_form_action(&self) -> Result<BotsAction, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        validate_mcp_form(&bot.id, &self.mcp_form).map(BotsAction::McpUpsert)
    }

    pub fn trigger_form_action(&self) -> Result<BotsAction, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        Ok(BotsAction::CreateTrigger(validate_bot_trigger_draft(&self.trigger_form)?.to_create_input(&bot.id)))
    }

    pub fn trigger_toggle_action(&self, trigger: &BotTrigger) -> BotsAction {
        BotsAction::TriggerToggle { id: trigger.id.clone(), enabled: !trigger.enabled }
    }

    pub fn skill_form_action(&self, slug: &str, markdown: &str) -> Result<BotsAction, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        let slug = validate_skill_slug(slug)?;
        if markdown.trim().is_empty() { return Err("SKILL.md content is required.".into()); }
        Ok(BotsAction::SkillUpsert(BotSkillUpsertInput { bot_id: bot.id.clone(), slug, markdown: markdown.into(), enabled: Some(true) }))
    }

    pub fn create_bot_action(&self, name: &str, agent: BotAgent) -> Result<BotsAction, String> {
        Ok(BotsAction::CreateBot(BotCreateInput { name: validate_bot_name(name)?, agent: Some(agent), ..Default::default() }))
    }

    pub fn create_automation_action(&self, title: &str, prompt: &str, kind: BotScheduleKind, expr: &str) -> Result<BotsAction, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        let title = title.trim();
        if title.is_empty() { return Err("Automation title is required.".into()); }
        if prompt.trim().is_empty() { return Err("Automation prompt is required.".into()); }
        validate_schedule_input(kind, expr)?;
        Ok(BotsAction::CreateAutomation(BotAutomationCreateInput {
            bot_id: bot.id.clone(), title: title.into(), prompt: prompt.into(), kind: None,
            schedule_kind: kind, schedule_expr: expr.trim().into(), enabled: Some(true),
        }))
    }

    pub fn import_external_action(&self, app: ExternalBotApp, source_path: &str, name_override: &str) -> Result<BotsAction, String> {
        crate::actions::external_import_action(app, source_path, name_override)
    }

    pub fn archive_import_action(&self, zip_path: &str) -> Result<BotsAction, String> {
        crate::actions::archive_import_action(zip_path, &self.import.name_override, self.import.import_memory)
    }

    pub fn apply_profile(&mut self, bot: &BotRecord, files: BotProfileFiles, purposes: Option<Purposes>) {
        Self::store_shared_soul(&self.soul_cache, bot.id.clone(), Some(files.soul.clone()));
        match purposes {
            Some(purposes) => self.profile = Some(ProfileBundle {
                files, draft: ProfileDraft::from_bot(bot),
                purpose_drafts: PurposeDrafts::from_purposes(bot, &purposes), purposes,
            }),
            None => if let Some(b) = self.profile.as_mut() {
                b.files = files;
            } else {
                let purposes = Purposes::default();
                self.profile = Some(ProfileBundle {
                    files, draft: ProfileDraft::from_bot(bot),
                    purpose_drafts: PurposeDrafts::from_purposes(bot, &purposes), purposes,
                });
            },
        }
    }

    pub fn run_sync(&mut self, backend: &Arc<BotsService>, action: BotsAction, now_ms: u64) -> Vec<BotsAction> {
        self.loading += 1;
        let outcome = execute_action(backend, &action);
        self.apply_outcome(outcome, now_ms)
    }

    /// Non-blocking persona lookup for UI/render paths: reads only `self.profile`
    /// and the shared in-memory soul cache. Never touches `std::fs`; warm the
    /// cache from a background thread via [`Self::prefetch_chat_persona`] or by
    /// filling [`Self::shared_soul_cache`] off the UI thread.
    pub fn chat_persona(&self, bot_id: &str) -> Option<BotChatPersona> {
        let bot = self.snapshot.bots.iter().find(|b| b.id == bot_id)?;
        let soul = self.profile.as_ref().filter(|_| self.selected_bot_id.as_deref() == Some(bot_id))
            .map(|p| p.files.soul.clone())
            .or_else(|| self.cached_chat_persona_soul(bot_id));
        Some(BotChatPersona {
            bot_id: bot.id.clone(), name: bot.name.clone(), role: bot.role.clone(),
            avatar: bot.avatar.clone(), accent_color: bot.accent_color,
            subtitle: extract_soul_description(soul.as_deref(), 180),
        })
    }

    pub fn cached_chat_persona_soul(&self, bot_id: &str) -> Option<String> {
        poison_free_lock(&self.soul_cache).get(bot_id).cloned().flatten()
    }

    pub fn soul_cache_contains(&self, bot_id: &str) -> bool {
        poison_free_lock(&self.soul_cache).contains_key(bot_id)
    }

    pub fn shared_soul_cache(&self) -> Arc<Mutex<HashMap<String, Option<String>>>> {
        self.soul_cache.clone()
    }

    /// Insert or replace one entry in a shared soul cache, keeping the map
    /// bounded to `SOUL_CACHE_MAX` entries. Safe to call from background threads.
    pub fn store_shared_soul(
        cache: &Arc<Mutex<HashMap<String, Option<String>>>>,
        bot_id: String,
        soul: Option<String>,
    ) {
        let mut guard = poison_free_lock(cache);
        if guard.len() >= SOUL_CACHE_MAX && !guard.contains_key(&bot_id) {
            if let Some(oldest) = guard.keys().next().cloned() {
                guard.remove(&oldest);
            }
        }
        guard.insert(bot_id, soul);
    }

    pub fn invalidate_chat_persona(&self, bot_id: &str) {
        poison_free_lock(&self.soul_cache).remove(bot_id);
    }

    /// Background-safe warm entry point: reads `SOUL.md` from disk into cache.
    /// Callers on the UI thread must run this on a background executor, never
    /// inside render or a synchronous UI event handler.
    pub fn prefetch_chat_persona(&self, bot_id: &str) {
        let Some(home_path) = self.snapshot.bots.iter().find(|b| b.id == bot_id).map(|b| b.home_path.clone()) else {
            return;
        };
        let soul = std::fs::read_to_string(std::path::Path::new(&home_path).join("SOUL.md")).ok();
        Self::store_shared_soul(&self.soul_cache, bot_id.to_string(), soul);
    }

    /// Warm all uncached bots' `SOUL.md` files (bounded by `SOUL_CACHE_MAX`).
    /// Call from a background task.
    pub fn prefetch_missing_chat_personas(&self) {
        let ids: Vec<String> = self.snapshot.bots.iter().map(|b| b.id.clone()).collect();
        for id in ids {
            if !self.soul_cache_contains(&id) {
                self.prefetch_chat_persona(&id);
            }
        }
    }

    pub fn cached_for_selected(&self) -> bool { self.profile.is_some() && !self.skills.is_empty() && self.observability.is_some() }

    pub fn reset_main_action(&mut self, bot_id: &str) -> BotsAction {
        self.select_workspace_tab(BotWorkspaceTab::Chat);
        BotsAction::ResetMainSession { bot_id: bot_id.into() }
    }

    /// Reserve uncached bots (inserting `None` placeholders so concurrent warm
    /// tasks never duplicate work) and return the `SOUL.md` paths for a
    /// background thread to read. Callers pass each result to
    /// [`Self::fill_shared_soul_file`] on a background executor.
    pub fn reserve_soul_prefetch(
        &self,
        only_bot: Option<&str>,
    ) -> (Arc<Mutex<HashMap<String, Option<String>>>>, Vec<(String, std::path::PathBuf)>) {
        let cache = self.soul_cache.clone();
        let mut batch = Vec::new();
        {
            let mut guard = poison_free_lock(&cache);
            for bot in &self.snapshot.bots {
                if only_bot.is_some_and(|id| id != bot.id.as_str()) {
                    continue;
                }
                if guard.contains_key(&bot.id) {
                    continue;
                }
                if guard.len() >= SOUL_CACHE_MAX {
                    if let Some(oldest) = guard.keys().next().cloned() {
                        guard.remove(&oldest);
                    }
                }
                guard.insert(bot.id.clone(), None);
                batch.push((bot.id.clone(), std::path::Path::new(&bot.home_path).join("SOUL.md")));
            }
        }
        (cache, batch)
    }

    /// Read one reserved `SOUL.md` path on a background thread and store the
    /// result into the shared soul cache.
    pub fn fill_shared_soul_file(
        cache: &Arc<Mutex<HashMap<String, Option<String>>>>,
        bot_id: &str,
        soul_path: &std::path::Path,
    ) {
        let soul = std::fs::read_to_string(soul_path).ok();
        Self::store_shared_soul(cache, bot_id.to_string(), soul);
    }

    pub fn thread_context(&self, bot_id: &str, session_id: &str) -> Option<BotThreadContext> {
        let bot = self.snapshot.bots.iter().find(|b| b.id == bot_id)?;
        let thread = bot.sessions.iter().find(|s| s.id == session_id || s.session_id == session_id)?;
        if thread.is_cancelled_task() { return None; }
        let (agent, provider, model, effort, permission) = resolve_thread_runtime(bot, thread.agent);
        let cwd = thread.worktree_path.clone().or_else(|| thread.cwd.clone())
            .filter(|s| !s.trim().is_empty()).unwrap_or_else(|| bot.home_path.clone());
        Some(BotThreadContext {
            bot_id: bot.id.clone(), bot_name: bot.name.clone(), bot_role: bot.role.clone(),
            avatar: bot.avatar.clone(), home_path: bot.home_path.clone(),
            provider, model, effort, permission, agent,
            thread_id: thread.id.clone(), conversation_id: thread.session_id.clone(),
            title: thread.title.clone(), title_auto: thread.title_auto,
            is_main: bot.is_main_session(&thread.id) || bot.is_main_session(&thread.session_id),
            cwd, worker_id: thread.worker_id.clone(),
        })
    }
}

pub fn run_status_counts(runs: &[BotAutomationRun]) -> (usize, usize, usize, usize, usize) {
    let (mut running, mut completed, mut quiet, mut failed, mut skipped) = (0, 0, 0, 0, 0);
    for r in runs {
        match r.status {
            BotAutomationRunStatus::Running => running += 1,
            BotAutomationRunStatus::Completed => completed += 1,
            BotAutomationRunStatus::Quiet => quiet += 1,
            BotAutomationRunStatus::Failed => failed += 1,
            BotAutomationRunStatus::Skipped => skipped += 1,
        }
    }
    (running, completed, quiet, failed, skipped)
}

pub fn run_summary_line(run: &BotAutomationRun) -> String {
    format!("{} · {} · {}", describe_run_trigger(run.trigger), run_status_label(run.status), format_duration_ms(run.duration_ms))
}

pub fn default_trigger_kind() -> BotTriggerKind { BotTriggerKind::UnmergedWorktree }

pub fn next_trigger_kind(kind: BotTriggerKind) -> BotTriggerKind {
    match kind {
        BotTriggerKind::UnmergedWorktree => BotTriggerKind::CiFailure,
        BotTriggerKind::CiFailure => BotTriggerKind::PrReviewComment,
        BotTriggerKind::PrReviewComment => BotTriggerKind::FileChange,
        BotTriggerKind::FileChange => BotTriggerKind::UnmergedWorktree,
    }
}

#[cfg(test)]
mod persona_cache_tests {
    use super::*;
    use crate::headless::fixture_snapshot;

    fn temp_home(tag: &str) -> std::path::PathBuf {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-persona-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp bot home");
        dir
    }

    fn state_with_bot_home(tag: &str) -> (BotsUiState, String, std::path::PathBuf) {
        let dir = temp_home(tag);
        std::fs::write(
            dir.join("SOUL.md"),
            "# Soul\n\nInitial reviewer persona paragraph.\n",
        )
        .expect("write SOUL.md");
        let mut snap = fixture_snapshot();
        assert!(!snap.bots.is_empty(), "fixture provides at least one bot");
        snap.bots.truncate(1);
        snap.bots[0].home_path = dir.to_string_lossy().into_owned();
        let id = snap.bots[0].id.clone();
        let mut state = BotsUiState::new(snap);
        // Ensure profile is not populated for this bot so cache path is exercised.
        state.profile = None;
        state.selected_bot_id = Some("different-selected-bot".into());
        (state, id, dir)
    }

    #[test]
    fn chat_persona_never_reads_disk_and_caches_warmed_soul() {
        let (state, bot_id, dir) = state_with_bot_home("hit");
        // Cold cache: file exists on disk, but non-blocking lookup must not read it.
        let cold = state.chat_persona(&bot_id).expect("persona for known bot");
        assert_eq!(cold.subtitle, None, "cold cache must not touch disk");

        state.prefetch_chat_persona(&bot_id);
        let warm1 = state.chat_persona(&bot_id).expect("persona");
        let warm2 = state.chat_persona(&bot_id).expect("persona");
        assert_eq!(warm1.subtitle, warm2.subtitle);
        assert_eq!(
            warm1.subtitle.as_deref(),
            Some("Initial reviewer persona paragraph.")
        );

        // Changing SOUL.md on disk does not change cached lookups (cache-hit semantics).
        std::fs::write(dir.join("SOUL.md"), "# Soul\n\nChanged on disk paragraph.\n")
            .expect("rewrite SOUL.md");
        let after1 = state.chat_persona(&bot_id).expect("persona");
        let after2 = state.chat_persona(&bot_id).expect("persona");
        assert_eq!(after1.subtitle, after2.subtitle);
        assert_eq!(after1.subtitle.as_deref(), warm1.subtitle.as_deref());

        // Explicit invalidation + warm reloads new contents.
        state.invalidate_chat_persona(&bot_id);
        assert!(!state.soul_cache_contains(&bot_id));
        state.prefetch_chat_persona(&bot_id);
        let refreshed = state.chat_persona(&bot_id).expect("persona");
        assert_eq!(refreshed.subtitle.as_deref(), Some("Changed on disk paragraph."));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn apply_profile_updates_cache_and_removal_or_home_change_invalidates() {
        let (mut state, bot_id, dir) = state_with_bot_home("profile");
        state.prefetch_chat_persona(&bot_id);
        let bot = state.snapshot.bots[0].clone();
        let mut files = BotProfileFiles {
            bot_id: bot_id.clone(),
            home_path: bot.home_path.clone(),
            soul: "# Soul\n\nProfile updated soul paragraph.\n".to_string(),
            memory: String::new(),
            memory_notes: Vec::new(),
        };
        state.apply_profile(&bot, files.clone(), None);
        // Select the bot so `self.profile` matches and `chat_persona` reads it;
        // also check the shared cache directly (profile-independent path).
        assert_eq!(
            state.cached_chat_persona_soul(&bot_id).as_deref(),
            Some("# Soul\n\nProfile updated soul paragraph.\n")
        );
        state.selected_bot_id = Some(bot_id.clone());
        assert_eq!(
            state.chat_persona(&bot_id).and_then(|p| p.subtitle).as_deref(),
            Some("Profile updated soul paragraph.")
        );

        // Non-selected bots with a different bot_id fall back to cached soul too.
        files.soul = "# Soul\n\nProfile updated soul paragraph.\n".to_string();
        assert_eq!(
            state.cached_chat_persona_soul(&bot_id).as_deref(),
            Some(files.soul.as_str())
        );

        // Changing home_path on snapshot update invalidates old cached soul.
        state.selected_bot_id = None;
        let mut snap2 = state.snapshot.clone();
        snap2.bots[0].home_path = dir.join("moved").to_string_lossy().into_owned();
        state.apply_snapshot(snap2);
        assert!(!state.soul_cache_contains(&bot_id), "home_path change evicts cache");

        // Removing bot from snapshot also evicts cache entry.
        state.prefetch_chat_persona(&bot_id);
        assert!(state.soul_cache_contains(&bot_id));
        let mut snap3 = state.snapshot.clone();
        snap3.bots.clear();
        state.apply_snapshot(snap3);
        assert!(!state.soul_cache_contains(&bot_id), "bot removal evicts cache");

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reserve_soul_prefetch_dedupes_and_bounds_cache() {
        let (state, bot_id, dir) = state_with_bot_home("reserve");
        let (_cache, batch1) = state.reserve_soul_prefetch(Some(&bot_id));
        assert_eq!(batch1.len(), 1);
        // Already reserved (placeholder present): second reserve returns nothing.
        let (_cache2, batch2) = state.reserve_soul_prefetch(Some(&bot_id));
        assert!(batch2.is_empty());
        for (id, path) in batch1 {
            BotsUiState::fill_shared_soul_file(&state.shared_soul_cache(), &id, &path);
        }
        assert_eq!(
            state.chat_persona(&bot_id).and_then(|p| p.subtitle).as_deref(),
            Some("Initial reviewer persona paragraph.")
        );

        // Capacity bound: inserting beyond SOUL_CACHE_MAX never exceeds cap.
        for i in 0..(SOUL_CACHE_MAX + 20) {
            BotsUiState::store_shared_soul(&state.shared_soul_cache(), format!("extra-{i}"), Some("x".into()));
        }
        assert!(state.shared_soul_cache().lock().map(|g| g.len()).unwrap_or(0) <= SOUL_CACHE_MAX);
        let _ = std::fs::remove_dir_all(dir);
    }
}
