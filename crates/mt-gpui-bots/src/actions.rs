//! Action enum, execution against `BotsService`, and result payloads.

use std::sync::Arc;

use mt_plugin_bots::home_fs::{BotHomeEntry, BotHomeFileContent};
use mt_plugin_bots::import_sources::{DiscoveredExternalBot, ExternalBotApp};
use mt_plugin_bots::look_around::BotSuggestion;
use mt_plugin_bots::memory_history::MemorySnapshot;
use mt_plugin_bots::mcp_tools::{
    BotMcpServerSummary, BotMcpTransport, LocalMcpServerCandidate, McpConnectivityResult,
};
use mt_plugin_bots::observability::{
    BotAttachmentsGcResult, BotObservabilitySummary, BotTranscriptSearchResponse,
};
use mt_plugin_bots::skills_manage::{
    BotSkillContent, BotSkillCopyInput, BotSkillScope, BotSkillSummary, BotSkillSyncSummary,
    BotSkillUpsertInput,
};
use mt_plugin_bots::transcript::BotRunTranscriptPage;
use mt_plugin_bots::types::{
    BotAgent, BotArchiveExportResult, BotArchiveImportResult, BotArchiveInspectResult,
    BotArchiveScanResult, BotAutomation, BotAutomationCreateInput, BotAutomationKind,
    BotAutomationRun, BotAutomationUpdateInput, BotCreateInput, BotHandoffCreateInput,
    BotHandoffRecord, BotItem, BotItemAttachmentInput, BotItemCreateInput, BotItemLinkInput,
    BotItemLinkKind, BotItemUpdateInput, BotLookAroundUpdateInput, BotMcpServerUpsertInput,
    BotPrStatus, BotProfileFiles, BotRecord, BotMemoryUndoResult, BotRunContinueInChatResult, BotScheduleKind,
    BotSessionRecord, BotSnapshot, BotStatus, BotSuggestionStartResult, BotTakeoverInput,
    BotTakeoverResult, BotTrigger, BotTriggerCreateInput, BotTriggerEvaluateResult,
    BotTriggerUpdateInput, BotUpdateInput,
};
use mt_plugin_bots::workspaces::Purposes;
use mt_plugin_bots::BotsService;

#[derive(Debug, Clone)]
pub enum BotsAction {
    Refresh,
    CreateBot(BotCreateInput),
    UpdateBot(BotUpdateInput),
    DeleteBot { bot_id: String, delete_files: bool },
    SetBotStatus { bot_id: String, status: BotStatus },

    LoadProfile { bot_id: String },
    SaveProfile { bot_id: String, update: Option<BotUpdateInput>, purposes: Vec<(String, String)> },
    WriteProfileFile { bot_id: String, file: String, content: String },
    AppendMemory { bot_id: String, text: String },
    ListMemoryHistory { bot_id: String },
    UndoMemorySnapshot { bot_id: String, snapshot_id: String },

    CreateItem(BotItemCreateInput),
    UpdateItem(BotItemUpdateInput),
    AnswerItem { item_id: String, answer: String, hold: bool, attachments: Vec<BotItemAttachmentInput> },
    RetryItemAnswer { bot_id: String, item_id: String },
    DiscardItemAnswer { bot_id: String, item_id: String },
    RunItem { item_id: String },
    SnoozeItem { item_id: String, until_iso: Option<String> },
    DeleteItem { item_id: String },
    LinkItem(BotItemLinkInput),
    UnlinkItem { item_id: String, kind: BotItemLinkKind, r#ref: String },
    ItemPrStatus { item_id: String, repo_path: String, pr_ref: String },
    ReleaseHeldAnswers { bot_id: String },
    ClearHeldAnswers { bot_id: String },
    ClearUsageLimit { target_id: String },

    CreateAutomation(BotAutomationCreateInput),
    UpdateAutomation(BotAutomationUpdateInput),
    DeleteAutomation { automation_id: String },
    RunAutomation { automation_id: String },
    TidyUpRunNow { bot_id: String },
    RunTranscriptRead { bot_id: String, run_id: String, offset: usize, limit: usize },
    RunContinueInChat { bot_id: String, run_id: String, prompt: Option<String> },

    CreateSession { bot_id: String, title: Option<String>, agent: Option<BotAgent> },
    /// Create a new bot thread in an explicit working directory and send it a
    /// handoff prompt ("Continue in a new session" from a bot chat).
    CreateContinuationSession { bot_id: String, title: Option<String>, agent: Option<BotAgent>, cwd: Option<String>, prompt: String },
    SelectSession { bot_id: String, session_id: String },
    DeleteSession { bot_id: String, session_id: String },
    ResetMainSession { bot_id: String },
    SessionUpdateConversation { bot_id: String, session_id: String, conversation_id: String },
    SessionUpdateTitle { bot_id: String, session_id: String, title: String, auto: bool },
    SessionDrainQueue { session_id: String },

    LoadMcp { bot_id: String },
    McpUpsert(BotMcpServerUpsertInput),
    McpDelete { bot_id: String, name: String },
    McpTest { bot_id: String, name: String },
    ToolsDiscoverLocal,

    LoadSkills { bot_id: String },
    SkillUpsert(BotSkillUpsertInput),
    SkillRead { bot_id: String, scope: BotSkillScope, slug: String, source_path: String },
    SkillToggle { bot_id: String, skill_key: String, enabled: bool },
    SkillDelete { bot_id: String, slug: String },
    SkillSync { bot_id: String },
    SkillCopyToBot(BotSkillCopyInput),

    CreateTrigger(BotTriggerCreateInput),
    UpdateTrigger(BotTriggerUpdateInput),
    DeleteTrigger { id: String },
    EvaluateTrigger { id: String },
    TriggerToggle { id: String, enabled: bool },

    LoadObservability { days: Option<u32> },
    SearchTranscripts { query: String, bot_id: Option<String>, limit: Option<usize> },
    AttachmentsGc { dry_run: bool },

    HandoffCreate(BotHandoffCreateInput),
    HomeList { bot_id: String, rel_path: Option<String> },
    HomeRead { bot_id: String, rel_path: String },
    HomeWrite { bot_id: String, rel_path: String, content: String },
    HomeDelete { bot_id: String, rel_path: String },

    LookAroundUpdate(BotLookAroundUpdateInput),
    LookAroundRunNow { bot_id: String },
    SuggestionStart { bot_id: String, suggestion_id: String },
    SuggestionDismiss { bot_id: String, suggestion_id: String },

    Takeover(BotTakeoverInput),
    TerminalSessionsUpdate { bot_id: String, terminal_session_ids: Vec<String> },

    ImportDiscoverExternal,
    ImportExternalBot { app: ExternalBotApp, source_path: String, name_override: Option<String> },
    ArchiveInspect { zip_path: String },
    ArchiveScan { bot_id: String, include_memory: bool },
    ArchiveExport { bot_id: String, dest_path: String, include_memory: bool, setup_note: Option<String> },
    ArchiveImport { zip_path: String, name_override: Option<String>, import_memory: bool },
}

impl BotsAction {
    pub fn label(&self) -> &'static str {
        use BotsAction as A;
        match self {
            A::Refresh => "Refresh",
            A::CreateBot(_) => "Create bot",
            A::UpdateBot(_) | A::SaveProfile { .. } => "Save profile",
            A::DeleteBot { .. } => "Delete bot",
            A::SetBotStatus { .. } => "Update bot status",
            A::LoadProfile { .. } => "Load profile",
            A::WriteProfileFile { .. } => "Write profile file",
            A::AppendMemory { .. } => "Append memory",
            A::ListMemoryHistory { .. } => "Load tidy-up history",
            A::UndoMemorySnapshot { .. } => "Undo memory snapshot",
            A::CreateItem(_) => "Create task",
            A::UpdateItem(_) => "Update task",
            A::AnswerItem { .. } => "Answer task",
            A::RetryItemAnswer { .. } => "Retry answer delivery",
            A::DiscardItemAnswer { .. } => "Discard answer delivery",
            A::RunItem { .. } => "Run task",
            A::SnoozeItem { .. } => "Snooze task",
            A::DeleteItem { .. } => "Delete task",
            A::LinkItem(_) => "Link task",
            A::UnlinkItem { .. } => "Unlink task",
            A::ItemPrStatus { .. } => "Check PR status",
            A::ReleaseHeldAnswers { .. } => "Release held answers",
            A::ClearHeldAnswers { .. } => "Clear held answers",
            A::ClearUsageLimit { .. } => "Clear usage limit",
            A::CreateAutomation(_) => "Create automation",
            A::UpdateAutomation(_) => "Update automation",
            A::DeleteAutomation { .. } => "Delete automation",
            A::RunAutomation { .. } => "Run automation",
            A::TidyUpRunNow { .. } => "Run memory tidy-up",
            A::RunTranscriptRead { .. } => "Read run transcript",
            A::RunContinueInChat { .. } => "Continue in chat",
            A::CreateSession { .. } => "Create thread",
            A::CreateContinuationSession { .. } => "Continue in a new session",
            A::SelectSession { .. } => "Select thread",
            A::DeleteSession { .. } => "Delete thread",
            A::ResetMainSession { .. } => "Reset Main thread",
            A::SessionUpdateConversation { .. } => "Update thread conversation",
            A::SessionUpdateTitle { .. } => "Rename thread",
            A::SessionDrainQueue { .. } => "Drain thread queue",
            A::LoadMcp { .. } => "Load MCP servers",
            A::McpUpsert(_) => "Save MCP server",
            A::McpDelete { .. } => "Delete MCP server",
            A::McpTest { .. } => "Test MCP server",
            A::ToolsDiscoverLocal => "Discover local MCP servers",
            A::LoadSkills { .. } => "Load skills",
            A::SkillUpsert(_) => "Save skill",
            A::SkillRead { .. } => "Read skill",
            A::SkillToggle { .. } => "Toggle skill",
            A::SkillDelete { .. } => "Delete skill",
            A::SkillSync { .. } => "Sync skills",
            A::SkillCopyToBot(_) => "Copy skill to bot",
            A::CreateTrigger(_) => "Create trigger",
            A::UpdateTrigger(_) => "Update trigger",
            A::DeleteTrigger { .. } => "Delete trigger",
            A::EvaluateTrigger { .. } => "Evaluate trigger",
            A::TriggerToggle { .. } => "Toggle trigger",
            A::LoadObservability { .. } => "Load observability",
            A::SearchTranscripts { .. } => "Search transcripts",
            A::AttachmentsGc { .. } => "Clean attachments",
            A::HandoffCreate(_) => "Create handoff",
            A::HomeList { .. } => "List home files",
            A::HomeRead { .. } => "Read home file",
            A::HomeWrite { .. } => "Save home file",
            A::HomeDelete { .. } => "Delete home file",
            A::LookAroundUpdate(_) => "Update look-around",
            A::LookAroundRunNow { .. } => "Run look-around now",
            A::SuggestionStart { .. } => "Start suggestion",
            A::SuggestionDismiss { .. } => "Dismiss suggestion",
            A::Takeover(_) => "Hand to bot",
            A::TerminalSessionsUpdate { .. } => "Update terminal sessions",
            A::ImportDiscoverExternal => "Discover external bots",
            A::ImportExternalBot { .. } => "Import external bot",
            A::ArchiveInspect { .. } => "Inspect archive",
            A::ArchiveScan { .. } => "Scan archive",
            A::ArchiveExport { .. } => "Export archive",
            A::ArchiveImport { .. } => "Import archive",
        }
    }

    pub fn bot_id(&self) -> Option<&str> {
        use BotsAction as A;
        match self {
            A::DeleteBot { bot_id, .. } | A::SetBotStatus { bot_id, .. } | A::LoadProfile { bot_id }
            | A::SaveProfile { bot_id, .. } | A::WriteProfileFile { bot_id, .. } | A::AppendMemory { bot_id, .. }
            | A::ListMemoryHistory { bot_id } | A::UndoMemorySnapshot { bot_id, .. }
            | A::CreateSession { bot_id, .. } | A::CreateContinuationSession { bot_id, .. } | A::SelectSession { bot_id, .. } | A::DeleteSession { bot_id, .. }
            | A::ResetMainSession { bot_id } | A::SessionUpdateConversation { bot_id, .. }
            | A::SessionUpdateTitle { bot_id, .. } | A::LoadMcp { bot_id } | A::McpDelete { bot_id, .. }
            | A::McpTest { bot_id, .. } | A::LoadSkills { bot_id } | A::SkillRead { bot_id, .. }
            | A::SkillToggle { bot_id, .. } | A::SkillDelete { bot_id, .. } | A::SkillSync { bot_id }
            | A::ReleaseHeldAnswers { bot_id } | A::ClearHeldAnswers { bot_id }
            | A::RetryItemAnswer { bot_id, .. } | A::DiscardItemAnswer { bot_id, .. }
            | A::RunTranscriptRead { bot_id, .. } | A::RunContinueInChat { bot_id, .. }
            | A::TidyUpRunNow { bot_id } | A::HomeList { bot_id, .. } | A::HomeRead { bot_id, .. }
            | A::HomeWrite { bot_id, .. } | A::HomeDelete { bot_id, .. } | A::LookAroundRunNow { bot_id }
            | A::SuggestionStart { bot_id, .. } | A::SuggestionDismiss { bot_id, .. }
            | A::TerminalSessionsUpdate { bot_id, .. } | A::ArchiveScan { bot_id, .. }
            | A::ArchiveExport { bot_id, .. } => Some(bot_id),
            A::CreateBot(i) => Some(&i.name),
            A::UpdateBot(i) => Some(&i.id),
            A::McpUpsert(i) => Some(&i.bot_id),
            A::SkillUpsert(i) => Some(&i.bot_id),
            A::SkillCopyToBot(i) => Some(&i.bot_id),
            A::CreateItem(i) => Some(&i.bot_id),
            A::CreateAutomation(i) => Some(&i.bot_id),
            A::CreateTrigger(i) => Some(&i.bot_id),
            A::LookAroundUpdate(i) => Some(&i.bot_id),
            A::HandoffCreate(i) => Some(&i.from_bot_id),
            A::Takeover(i) => Some(&i.bot_id),
            A::SearchTranscripts { bot_id, .. } => bot_id.as_deref(),
            _ => None,
        }
    }

    pub fn needs_snapshot_refresh(&self) -> bool {
        use BotsAction as A;
        !matches!(
            self,
            A::LoadProfile { .. } | A::WriteProfileFile { .. } | A::AppendMemory { .. }
            | A::ListMemoryHistory { .. }
            | A::ItemPrStatus { .. } | A::RunTranscriptRead { .. } | A::LoadMcp { .. }
            | A::McpTest { .. } | A::ToolsDiscoverLocal | A::LoadSkills { .. }
            | A::SkillRead { .. } | A::LoadObservability { .. } | A::SearchTranscripts { .. }
            | A::AttachmentsGc { .. } | A::HomeList { .. } | A::HomeRead { .. }
            | A::HomeWrite { .. } | A::HomeDelete { .. } | A::ImportDiscoverExternal
            | A::ArchiveInspect { .. } | A::ArchiveScan { .. } | A::ArchiveExport { .. }
        )
    }
}

#[derive(Debug, Clone)]
pub enum ActionData {
    None,
    Bot(BotRecord),
    Profile { files: BotProfileFiles, purposes: Option<Purposes> },
    MemoryHistory(Vec<MemorySnapshot>),
    MemoryUndo(Box<BotMemoryUndoResult>),
    McpServers(Vec<BotMcpServerSummary>),
    McpTest(McpConnectivityResult),
    LocalCandidates(Vec<LocalMcpServerCandidate>),
    Skills(Vec<BotSkillSummary>),
    SkillSynced { skills: Vec<BotSkillSummary>, summary: BotSkillSyncSummary },
    SkillContent(BotSkillContent),
    Observability(BotObservabilitySummary),
    TranscriptSearch(BotTranscriptSearchResponse),
    Gc(BotAttachmentsGcResult),
    Discovered(Vec<DiscoveredExternalBot>),
    ArchiveInspect(BotArchiveInspectResult),
    ArchiveScan(BotArchiveScanResult),
    ArchiveExport(BotArchiveExportResult),
    ArchiveImport(BotArchiveImportResult),
    TriggerEvaluation(Box<BotTriggerEvaluateResult>),
    AutomationRun(Box<BotAutomationRun>),
    Item(Box<BotItem>),
    Session(Box<BotSessionRecord>),
    Automation(Box<BotAutomation>),
    Trigger(Box<BotTrigger>),
    HomeEntries(Vec<BotHomeEntry>),
    HomeFile(BotHomeFileContent),
    Handoff(Box<BotHandoffRecord>),
    QueueCount { released: bool, count: usize },
    UsageLimitCleared(bool),
    RunTranscript(Box<BotRunTranscriptPage>),
    ContinueInChat(Box<BotRunContinueInChatResult>),
    SuggestionStarted(Box<BotSuggestionStartResult>),
    SuggestionDismissed(Box<BotSuggestion>),
    Takeover(Box<BotTakeoverResult>),
    PrStatus { item_id: String, status: Option<BotPrStatus> },
}

#[derive(Debug, Clone)]
pub struct ActionOutcome {
    pub action: BotsAction,
    pub result: Result<ActionData, String>,
    pub snapshot: Option<BotSnapshot>,
    pub snapshot_error: Option<String>,
}

impl ActionOutcome {
    pub fn error(&self) -> Option<&str> {
        match &self.result { Err(err) => Some(err.as_str()), Ok(_) => self.snapshot_error.as_deref() }
    }
    pub fn is_ok(&self) -> bool { self.result.is_ok() && self.snapshot_error.is_none() }
}

fn run_backend(svc: &Arc<BotsService>, action: &BotsAction) -> Result<ActionData, String> {
    use ActionData as D;
    use BotsAction as A;
    match action {
        A::Refresh => Ok(D::None),
        A::CreateBot(i) => svc.create_bot(i.clone()).map(D::Bot),
        A::UpdateBot(i) => svc.update_bot(i.clone()).map(D::Bot),
        A::DeleteBot { bot_id, delete_files } => svc.delete_bot(bot_id, *delete_files).map(|_| D::None),
        A::SetBotStatus { bot_id, status } => svc.update_bot(BotUpdateInput { id: bot_id.clone(), status: Some(*status), ..Default::default() }).map(D::Bot),
        A::LoadProfile { bot_id } => Ok(D::Profile { files: svc.read_profile(bot_id)?, purposes: Some(svc.workspace_purposes(bot_id)?) }),
        A::SaveProfile { bot_id, update, purposes } => {
            if let Some(i) = update { svc.update_bot(i.clone())?; }
            for (pid, text) in purposes { svc.set_workspace_purpose(bot_id, pid, text, "owner")?; }
            Ok(D::Profile { files: svc.read_profile(bot_id)?, purposes: Some(svc.workspace_purposes(bot_id)?) })
        }
        A::WriteProfileFile { bot_id, file, content } => svc.write_profile(bot_id, file, content).map(|files| D::Profile { files, purposes: None }),
        A::AppendMemory { bot_id, text } => svc.append_memory(bot_id, text).map(|files| D::Profile { files, purposes: None }),
        A::ListMemoryHistory { bot_id } => svc.list_memory_history(bot_id).map(D::MemoryHistory),
        A::UndoMemorySnapshot { bot_id, snapshot_id } => svc.undo_memory_snapshot(bot_id, snapshot_id).map(|r| D::MemoryUndo(Box::new(r))),
        A::CreateItem(i) => svc.create_item(i.clone()).map(|v| D::Item(Box::new(v))),
        A::UpdateItem(i) => svc.update_item(i.clone()).map(|v| D::Item(Box::new(v))),
        A::AnswerItem { item_id, answer, hold, attachments } => svc.answer_item(item_id, answer, *hold, attachments.clone()).map(|v| D::Item(Box::new(v))),
        A::RetryItemAnswer { bot_id, item_id } => svc.retry_item_answer(bot_id, item_id).map(|v| D::Item(Box::new(v))),
        A::DiscardItemAnswer { bot_id, item_id } => svc.discard_item_answer(bot_id, item_id).map(|v| D::Item(Box::new(v))),
        A::RunItem { item_id } => svc.run_item(item_id).map(|v| D::Item(Box::new(v))),
        A::SnoozeItem { item_id, until_iso } => svc.snooze_item(item_id, until_iso.clone()).map(|v| D::Item(Box::new(v))),
        A::DeleteItem { item_id } => svc.delete_item(item_id).map(|_| D::None),
        A::LinkItem(i) => svc.link_item(None, i.clone()).map_err(|(_, m)| m).map(|v| D::Item(Box::new(v))),
        A::UnlinkItem { item_id, kind, r#ref } => svc.unlink_item(None, item_id, *kind, r#ref).map_err(|(_, m)| m).map(|v| D::Item(Box::new(v))),
        A::ItemPrStatus { item_id, repo_path, pr_ref } => Ok(D::PrStatus { item_id: item_id.clone(), status: mt_plugin_bots::local_tools::fetch_pr_status(repo_path, pr_ref) }),
        A::ReleaseHeldAnswers { bot_id } => svc.release_held_answers(bot_id).map(|count| D::QueueCount { released: true, count }),
        A::ClearHeldAnswers { bot_id } => svc.clear_held_answers(bot_id).map(|count| D::QueueCount { released: false, count }),
        A::ClearUsageLimit { target_id } => Ok(D::UsageLimitCleared(svc.clear_usage_limit_stop(target_id))),
        A::CreateAutomation(i) => svc.create_automation(i.clone()).map(|v| D::Automation(Box::new(v))),
        A::UpdateAutomation(i) => svc.update_automation(i.clone()).map(|v| D::Automation(Box::new(v))),
        A::DeleteAutomation { automation_id } => svc.delete_automation(automation_id).map(|_| D::None),
        A::RunAutomation { automation_id } => svc.run_automation_now(automation_id).map(|v| D::AutomationRun(Box::new(v))),
        A::TidyUpRunNow { bot_id } => {
            let auto = match svc.snapshot().automations.into_iter().find(|a| a.bot_id == *bot_id && a.kind == BotAutomationKind::TidyUp) {
                Some(a) => a,
                None => svc.create_automation(BotAutomationCreateInput {
                    bot_id: bot_id.clone(), title: crate::forms::TIDY_UP_TITLE.into(), prompt: crate::forms::TIDY_UP_PROMPT.into(),
                    kind: Some(BotAutomationKind::TidyUp), schedule_kind: BotScheduleKind::Cron,
                    schedule_expr: crate::forms::TIDY_UP_SCHEDULE_EXPR.into(), enabled: Some(true),
                })?,
            };
            svc.run_automation_now(&auto.id).map(|v| D::AutomationRun(Box::new(v)))
        }
        A::RunTranscriptRead { bot_id, run_id, offset, limit } => svc.read_run_transcript(bot_id, run_id, *offset, *limit).map(|v| D::RunTranscript(Box::new(v))),
        A::RunContinueInChat { bot_id, run_id, prompt } => svc.continue_run_in_chat(bot_id, run_id, prompt.clone()).map(|v| D::ContinueInChat(Box::new(v))),
        A::CreateSession { bot_id, title, agent } => svc.session_create(bot_id, title.clone(), *agent).map(|v| D::Session(Box::new(v))),
        A::CreateContinuationSession { bot_id, title, agent, cwd, .. } => svc.session_create_in_dir(bot_id, title.clone(), *agent, cwd.clone()).map(|v| D::Session(Box::new(v))),
        A::SelectSession { bot_id, session_id } => svc.session_select(bot_id, session_id).map(D::Bot),
        A::DeleteSession { bot_id, session_id } => svc.session_delete(bot_id, session_id).map(D::Bot),
        A::ResetMainSession { bot_id } => svc.session_reset_main(bot_id).map(|v| D::Session(Box::new(v))),
        A::SessionUpdateConversation { bot_id, session_id, conversation_id } => svc.session_update_conversation(bot_id, session_id, conversation_id).map(D::Bot),
        A::SessionUpdateTitle { bot_id, session_id, title, auto } => svc.session_update_title(bot_id, session_id, title, *auto).map(D::Bot),
        A::SessionDrainQueue { session_id } => Ok(D::QueueCount { released: true, count: svc.drain_session_queue(session_id) }),
        A::LoadMcp { bot_id } => svc.tools_list(bot_id).map(D::McpServers),
        A::McpUpsert(i) => { svc.tools_upsert(i.clone())?; svc.tools_list(&i.bot_id).map(D::McpServers) }
        A::McpDelete { bot_id, name } => { svc.tools_delete(bot_id, name)?; svc.tools_list(bot_id).map(D::McpServers) }
        A::McpTest { bot_id, name } => svc.tools_test(bot_id, name).map(D::McpTest),
        A::ToolsDiscoverLocal => Ok(D::LocalCandidates(mt_plugin_bots::mcp_tools::discover_local_mcp_servers())),
        A::LoadSkills { bot_id } => svc.skills_list(bot_id).map(D::Skills),
        A::SkillUpsert(i) => { svc.skills_upsert(i.clone())?; svc.skills_list(&i.bot_id).map(D::Skills) }
        A::SkillRead { bot_id, scope, slug, source_path } => svc.skills_read(bot_id, *scope, slug, (!source_path.trim().is_empty()).then_some(source_path.as_str())).map(D::SkillContent),
        A::SkillToggle { bot_id, skill_key, enabled } => svc.skills_toggle(bot_id, skill_key, *enabled).map(D::Skills),
        A::SkillDelete { bot_id, slug } => { svc.skills_delete(bot_id, slug)?; svc.skills_list(bot_id).map(D::Skills) }
        A::SkillSync { bot_id } => { let summary = svc.skills_sync(bot_id)?; Ok(D::SkillSynced { skills: svc.skills_list(bot_id)?, summary }) }
        A::SkillCopyToBot(i) => { svc.skills_copy_to_bot(i.clone())?; svc.skills_list(&i.bot_id).map(D::Skills) }
        A::CreateTrigger(i) => svc.create_trigger(i.clone()).map(|v| D::Trigger(Box::new(v))),
        A::UpdateTrigger(i) => svc.update_trigger(i.clone()).map(|v| D::Trigger(Box::new(v))),
        A::DeleteTrigger { id } => svc.delete_trigger(id).map(|_| D::None),
        A::EvaluateTrigger { id } => svc.evaluate_trigger_now(id).map(|v| D::TriggerEvaluation(Box::new(v))),
        A::TriggerToggle { id, enabled } => svc.update_trigger(BotTriggerUpdateInput { id: id.clone(), enabled: Some(*enabled), ..Default::default() }).map(|v| D::Trigger(Box::new(v))),
        A::LoadObservability { days } => Ok(D::Observability(svc.observability_summary(*days))),
        A::SearchTranscripts { query, bot_id, limit } => Ok(D::TranscriptSearch(svc.transcript_search(query, bot_id.as_deref(), None, *limit))),
        A::AttachmentsGc { dry_run } => Ok(D::Gc(svc.attachments_gc(*dry_run))),
        A::HandoffCreate(i) => svc.create_handoff(i.clone()).map(|v| D::Handoff(Box::new(v))),
        A::HomeList { bot_id, rel_path } => svc.home_list(bot_id, rel_path.as_deref()).map(D::HomeEntries),
        A::HomeRead { bot_id, rel_path } => svc.home_read(bot_id, rel_path).map(D::HomeFile),
        A::HomeWrite { bot_id, rel_path, content } => { svc.home_write(bot_id, rel_path, content)?; svc.home_list(bot_id, None).map(D::HomeEntries) }
        A::HomeDelete { bot_id, rel_path } => { svc.home_delete(bot_id, rel_path)?; svc.home_list(bot_id, None).map(D::HomeEntries) }
        A::LookAroundUpdate(i) => svc.update_look_around(i.clone()).map(D::Bot),
        A::LookAroundRunNow { bot_id } => svc.run_look_around_now(bot_id).map(|v| D::AutomationRun(Box::new(v))),
        A::SuggestionStart { bot_id, suggestion_id } => svc.start_suggestion(bot_id, suggestion_id).map(|v| D::SuggestionStarted(Box::new(v))),
        A::SuggestionDismiss { bot_id, suggestion_id } => svc.dismiss_suggestion(bot_id, suggestion_id).map(|v| D::SuggestionDismissed(Box::new(v))),
        A::Takeover(i) => svc.takeover(i.clone()).map(|v| D::Takeover(Box::new(v))),
        A::TerminalSessionsUpdate { bot_id, terminal_session_ids } => svc.update_terminal_sessions(bot_id, terminal_session_ids.clone()).map(D::Bot),
        A::ImportDiscoverExternal => Ok(D::Discovered(mt_plugin_bots::import_sources::discover_all_external_bots())),
        A::ImportExternalBot { app, source_path, name_override } => svc.import_external_bot(*app, source_path, name_override.clone()).map(|r| D::Bot(r.bot)),
        A::ArchiveInspect { zip_path } => svc.archive_inspect(zip_path).map(D::ArchiveInspect),
        A::ArchiveScan { bot_id, include_memory } => svc.archive_scan(bot_id, *include_memory).map(D::ArchiveScan),
        A::ArchiveExport { bot_id, dest_path, include_memory, setup_note } => svc.archive_export(bot_id, dest_path, *include_memory, setup_note.clone()).map(D::ArchiveExport),
        A::ArchiveImport { zip_path, name_override, import_memory } => svc.archive_import(zip_path, name_override.clone(), *import_memory).map(D::ArchiveImport),
    }
}

pub fn execute_action(service: &Arc<BotsService>, action: &BotsAction) -> ActionOutcome {
    let result = run_backend(service, action);
    let snapshot = (action.needs_snapshot_refresh() && result.is_ok()).then(|| service.snapshot());
    ActionOutcome { action: action.clone(), result, snapshot, snapshot_error: None }
}

pub fn load_actions_for_bot(bot_id: &str) -> Vec<BotsAction> {
    vec![
        BotsAction::LoadProfile { bot_id: bot_id.into() },
        BotsAction::LoadMcp { bot_id: bot_id.into() },
        BotsAction::LoadSkills { bot_id: bot_id.into() },
        BotsAction::LoadObservability { days: None },
    ]
}

fn non_empty_opt(raw: &str) -> Option<String> {
    let t = raw.trim();
    (!t.is_empty()).then(|| t.to_string())
}

pub fn external_import_action(app: ExternalBotApp, source_path: &str, name_override: &str) -> Result<BotsAction, String> {
    let path = source_path.trim();
    if path.is_empty() { return Err("Source path is required.".into()); }
    Ok(BotsAction::ImportExternalBot { app, source_path: path.into(), name_override: non_empty_opt(name_override) })
}

pub fn archive_import_action(zip_path: &str, name_override: &str, import_memory: bool) -> Result<BotsAction, String> {
    let path = zip_path.trim();
    if path.is_empty() { return Err("Archive path is required.".into()); }
    Ok(BotsAction::ArchiveImport { zip_path: path.into(), name_override: non_empty_opt(name_override), import_memory })
}

pub fn archive_export_action(bot_id: &str, dest_path: &str, include_memory: bool, setup_note: &str) -> Result<BotsAction, String> {
    if bot_id.trim().is_empty() { return Err("No bot selected.".into()); }
    let dest = dest_path.trim();
    if dest.is_empty() { return Err("Destination archive path is required.".into()); }
    if !dest.to_ascii_lowercase().ends_with(".zip") { return Err("Destination archive path must end with .zip.".into()); }
    Ok(BotsAction::ArchiveExport {
        bot_id: bot_id.into(), dest_path: dest.into(), include_memory, setup_note: non_empty_opt(setup_note),
    })
}

pub fn default_mcp_transport() -> BotMcpTransport { BotMcpTransport::Stdio }
