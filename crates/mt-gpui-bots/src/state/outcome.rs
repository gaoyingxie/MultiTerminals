//! `BotsUiState::apply_outcome` — applies completed background [`ActionOutcome`]s
//! and returns follow-up actions to dispatch.

use crate::actions::{load_actions_for_bot, ActionData, ActionOutcome, BotsAction};
use crate::events::BotsViewEvent;
use crate::forms::{format_transcript_line, RunTranscriptState};
use crate::model::format_gc_summary_text;
use crate::state::BotsUiState;

fn is_quiet_action(action: &BotsAction) -> bool {
    use BotsAction as A;
    matches!(
        action,
        A::Refresh | A::LoadProfile { .. } | A::ListMemoryHistory { .. } | A::LoadMcp { .. } | A::LoadSkills { .. }
        | A::LoadObservability { .. } | A::McpTest { .. } | A::ImportDiscoverExternal
        | A::ArchiveInspect { .. } | A::ArchiveScan { .. } | A::EvaluateTrigger { .. }
        | A::HomeList { .. } | A::HomeRead { .. } | A::SkillRead { .. }
        | A::ToolsDiscoverLocal | A::ItemPrStatus { .. } | A::RunTranscriptRead { .. }
        | A::SelectSession { .. }
    )
}

impl BotsUiState {
    pub fn apply_outcome(&mut self, outcome: ActionOutcome, _now_ms: u64) -> Vec<BotsAction> {
        self.loading = self.loading.saturating_sub(1);
        let mut followups = Vec::new();
        let label = outcome.action.label();
        let mut selected_changed = false;

        match &outcome.result {
            Err(err) => self.error = Some(format!("{label}: {err}")),
            Ok(data) => {
                self.error = None;
                if !is_quiet_action(&outcome.action) { self.notice = Some(format!("{label} done.")); }
                self.apply_outcome_data(&outcome, data, &mut selected_changed, &mut followups);
            }
        }

        if let Some(snapshot) = outcome.snapshot {
            if self.apply_snapshot(snapshot) { selected_changed = true; }
        }
        if let Some(err) = &outcome.snapshot_error {
            self.error = Some(format!("Refresh snapshot: {err}"));
        }
        if matches!(outcome.action, BotsAction::Refresh) && outcome.result.is_ok() && !self.pending_wakes.is_empty() {
            self.events_out.push(BotsViewEvent::SnapshotUpdated);
        }
        if let Some(bot_id) = self.selected_bot_id.clone() {
            if selected_changed || matches!(outcome.action, BotsAction::Refresh) {
                followups.extend(load_actions_for_bot(&bot_id));
            }
        }
        followups
    }

    fn apply_outcome_data(
        &mut self,
        outcome: &ActionOutcome,
        data: &ActionData,
        selected_changed: &mut bool,
        followups: &mut Vec<BotsAction>,
    ) {
        match data {
            ActionData::Bot(record) => {
                if matches!(outcome.action, BotsAction::CreateBot(_) | BotsAction::ImportExternalBot { .. } | BotsAction::ArchiveImport { .. }) {
                    self.select_created_bot(&record.id);
                    *selected_changed = true;
                }
            }
            ActionData::Profile { files, purposes } => {
                let bot = outcome.snapshot.as_ref().and_then(|s| s.bots.iter().find(|b| b.id == files.bot_id).cloned())
                    .or_else(|| self.snapshot.bots.iter().find(|b| b.id == files.bot_id).cloned());
                if let Some(bot) = bot { self.apply_profile(&bot, files.clone(), purposes.clone()); }
            }
            ActionData::MemoryHistory(list) => {
                if let BotsAction::ListMemoryHistory { bot_id } = &outcome.action {
                    if list.is_empty() { self.snapshot.memory_history.remove(bot_id); }
                    else { self.snapshot.memory_history.insert(bot_id.clone(), list.clone()); }
                }
            }
            ActionData::MemoryUndo(result) => {
                self.notice = Some(result.message.clone());
                let bot = outcome.snapshot.as_ref()
                    .and_then(|s| s.bots.iter().find(|b| b.id == result.bot_id).cloned())
                    .or_else(|| self.snapshot.bots.iter().find(|b| b.id == result.bot_id).cloned());
                if let Some(bot) = bot { self.apply_profile(&bot, result.profile.clone(), None); }
                if result.memory_history.is_empty() { self.snapshot.memory_history.remove(&result.bot_id); }
                else { self.snapshot.memory_history.insert(result.bot_id.clone(), result.memory_history.clone()); }
            }
            ActionData::McpServers(s) => self.mcp_servers = s.clone(),
            ActionData::McpTest(r) => {
                self.mcp_test = Some(r.clone());
                self.notice = Some(format!("{}: {} ({} ms)", r.server_name, r.message, r.latency_ms));
            }
            ActionData::LocalCandidates(c) => {
                self.mcp_discover = c.clone();
                self.notice = Some(format!("Found {} local MCP server(s).", c.len()));
            }
            ActionData::Skills(s) => self.skills = s.clone(),
            ActionData::SkillSynced { skills, summary } => {
                self.skills = skills.clone();
                self.skill_sync = Some(summary.clone());
                let warn = if summary.warnings.is_empty() { String::new() } else { format!(" · {} warning(s)", summary.warnings.len()) };
                self.notice = Some(format!("Synced {} mounted skill(s) · bot {} · project {}{warn}", summary.mounted_count, summary.bot_count, summary.project_count));
            }
            ActionData::SkillContent(c) => self.skill_viewer = Some(c.clone()),
            ActionData::Observability(s) => self.observability = Some(s.clone()),
            ActionData::TranscriptSearch(r) => self.transcript_search = Some(r.clone()),
            ActionData::Gc(r) => {
                self.gc_result = Some(r.clone());
                self.notice = Some(format_gc_summary_text(r));
            }
            ActionData::Discovered(items) => {
                self.import.discovered = items.clone();
                self.notice = Some(format!("Found {} external bot(s).", items.len()));
            }
            ActionData::ArchiveInspect(r) => self.import.archive_inspect = Some(r.clone()),
            ActionData::ArchiveScan(r) => {
                self.import.archive_scan = Some(r.clone());
                self.export_scan = Some(r.clone());
                self.notice = Some(if r.clean {
                    format!("Secret scan clean · {} entries.", r.entry_names.len())
                } else {
                    format!("Secret scan found {} issue(s).", r.findings.len())
                });
            }
            ActionData::ArchiveExport(r) => {
                self.export_result = Some(r.clone());
                if r.exported {
                    self.notice = Some(format!("Exported archive to {}.", r.dest_path.clone().unwrap_or_default()));
                } else {
                    self.error = Some(r.blocked_reason.clone().unwrap_or_else(|| "export blocked".into()));
                }
            }
            ActionData::ArchiveImport(r) => { self.select_created_bot(&r.bot.id); *selected_changed = true; }
            ActionData::TriggerEvaluation(r) => {
                self.trigger_eval = Some((**r).clone());
                self.notice = Some(r.summary.clone());
            }
            ActionData::Item(item) => {
                match &outcome.action {
                    BotsAction::AnswerItem { hold, .. } => {
                        self.notice = Some(if *hold { "Answer saved and held for batch.".into() } else { "Answer sent.".into() });
                    }
                    BotsAction::RetryItemAnswer { .. } => {
                        self.notice = Some("Answer delivery retried.".into());
                    }
                    BotsAction::DiscardItemAnswer { .. } => {
                        self.notice = Some("Answer delivery discarded.".into());
                    }
                    _ => {}
                }
                if matches!(outcome.action, BotsAction::DeleteItem { .. }) && self.selected_item_id.as_deref() == Some(item.id.as_str()) {
                    self.selected_item_id = None;
                }
            }
            ActionData::Session(session) => {
                if matches!(outcome.action, BotsAction::ResetMainSession { .. }) {
                    self.notice = Some("Main thread reset — previous Main archived.".into());
                    if let Some(old_main) = self.snapshot.bots.iter().find(|b| b.id == session.bot_id)
                        .and_then(|b| b.main_session().map(|s| s.id.clone())).filter(|id| id != &session.id)
                    {
                        self.events_out.push(BotsViewEvent::CloseBotChat { session_id: old_main });
                    }
                } else if let BotsAction::CreateContinuationSession { prompt, .. } = &outcome.action {
                    self.notice = Some(format!("Continued in new thread: {}", session.title));
                    // ContinueInChat carries the handoff prompt into the launch;
                    // OpenBotChat then keeps it (its handler reuses a pending
                    // request for the same bot/thread).
                    self.events_out.push(BotsViewEvent::ContinueInChat {
                        bot_id: session.bot_id.clone(),
                        session_id: session.id.clone(),
                        run_id: String::new(),
                        text: Some(prompt.clone()),
                    });
                } else {
                    self.notice = Some(format!("Thread created: {}", session.title));
                }
                self.events_out.push(BotsViewEvent::OpenBotChat { bot_id: session.bot_id.clone(), session_id: session.id.clone() });
                let active_is_new = outcome.snapshot.as_ref().and_then(|s| s.bots.iter().find(|b| b.id == session.bot_id)).and_then(|b| b.active_session_id.as_deref()).is_some_and(|aid| aid == session.id || aid == session.session_id);
                if matches!(outcome.action, BotsAction::ResetMainSession { .. }) && !active_is_new { followups.push(BotsAction::SelectSession { bot_id: session.bot_id.clone(), session_id: session.id.clone() }); }
            }
            ActionData::HomeEntries(entries) => {
                self.apply_home_entries(entries.clone());
                match &outcome.action {
                    BotsAction::HomeWrite { bot_id, rel_path, .. } => {
                        self.begin_home_write(rel_path);
                        followups.push(BotsAction::LoadProfile { bot_id: bot_id.clone() });
                        if let Some(sel) = self.home_selected.clone() {
                            followups.push(BotsAction::HomeRead { bot_id: bot_id.clone(), rel_path: sel });
                        }
                    }
                    BotsAction::HomeDelete { bot_id, rel_path } => {
                        if self.home_selected.as_deref() == Some(rel_path.as_str()) {
                            self.home_selected = None;
                            self.home_file = None;
                            self.home_draft.clear();
                            self.home_dirty = false;
                        }
                        followups.push(BotsAction::LoadProfile { bot_id: bot_id.clone() });
                    }
                    _ => {}
                }
            }
            ActionData::HomeFile(file) => {
                self.home_file = Some(file.clone());
                self.home_selected = Some(file.rel_path.clone());
                self.home_dirty = false;
                if file.binary {
                    self.home_draft.clear();
                    self.home_status = Some("Binary or non-text file cannot be edited.".into());
                } else {
                    self.home_draft = file.content.clone().unwrap_or_default();
                    self.home_status = Some(format!("Opened {}", file.rel_path));
                }
            }
            ActionData::Handoff(h) => {
                self.handoff.title.clear();
                self.handoff.message.clear();
                self.notice = Some(format!("Handoff sent to {}.", h.to_bot_name));
            }
            ActionData::QueueCount { released, count } => {
                self.notice = Some(if *released { format!("Released {count} queued answer(s).") } else { format!("Cleared {count} held answer(s).") });
            }
            ActionData::UsageLimitCleared(ok) => {
                self.notice = Some(if *ok { "Usage limit cleared.".into() } else { "No usage limit stop matched.".into() });
            }
            ActionData::PrStatus { item_id, status } => {
                self.apply_pr_status(item_id, status.clone());
                self.notice = Some(match status {
                    Some(pr) => format!("PR #{}: {} ({})", pr.number, pr.state, pr.title),
                    None => "PR status unavailable.".into(),
                });
            }
            ActionData::RunTranscript(page) => {
                if let BotsAction::RunTranscriptRead { bot_id, run_id, offset, limit } = &outcome.action {
                    self.run_transcript = Some(RunTranscriptState {
                        bot_id: bot_id.clone(), run_id: run_id.clone(), offset: *offset, limit: *limit,
                        total: page.total, truncated: page.truncated,
                        lines: page.lines.iter().map(format_transcript_line).collect(),
                    });
                }
            }
            ActionData::ContinueInChat(result) => {
                let run_id = match &outcome.action { BotsAction::RunContinueInChat { run_id, .. } => run_id.as_str(), _ => "" };
                self.apply_run_continue_result(result, run_id);
            }
            ActionData::SuggestionStarted(r) => self.apply_suggestion_start(r),
            ActionData::SuggestionDismissed(s) => self.notice = Some(format!("Dismissed suggestion: {}", s.title)),
            ActionData::Takeover(result) => {
                self.select_created_bot(&result.bot.id);
                *selected_changed = true;
                self.notice = Some(format!("Handed project to {}.", result.bot.name));
                if let BotsAction::Takeover(i) = &outcome.action {
                    self.events_out.push(BotsViewEvent::Takeover {
                        bot_id: i.bot_id.clone(), project_path: i.project_path.clone(),
                        goal: i.goal.clone(), fresh: i.create_new_session.unwrap_or(false),
                    });
                }
                self.events_out.push(BotsViewEvent::OpenBotChat { bot_id: result.bot.id.clone(), session_id: result.session.id.clone() });
            }
            ActionData::Automation(_) | ActionData::Trigger(_) | ActionData::AutomationRun(_) | ActionData::None => {}
        }
    }
}
