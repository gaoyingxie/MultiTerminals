//! `BotsUiState` action builders, external event ingestion, draft controllers,
//! and derived list selectors.

use std::collections::HashSet;

use mt_plugin_bots::delivery_queue::BotQueuedDelivery;
use mt_plugin_bots::home_fs::BotHomeEntry;
use mt_plugin_bots::look_around::{BotSuggestion, BotSuggestionStatus};
use mt_plugin_bots::mcp_tools::{BotMcpServerSummary, LocalMcpServerCandidate};
use mt_plugin_bots::observability::BotObservabilityBotRow;
use mt_plugin_bots::skills_manage::{BotSkillCopyInput, BotSkillScope, BotSkillSummary, BotSkillUpsertInput};
use mt_plugin_bots::types::{
    BotAgent, BotAutomation, BotAutomationCreateInput, BotAutomationKind, BotAutomationProgressEvent,
    BotAutomationProgressPhase, BotAutomationUpdateInput, BotHandoffRecord, BotItem,
    BotItemLinkInput, BotItemLinkKind, BotItemPriority, BotItemStatus, BotItemUpdateInput,
    BotLinkedProject, BotPrStatus, BotRecord, BotRunContinueInChatResult, BotScheduleKind,
    BotSessionRecord, BotSuggestionStartResult, BotTrigger, BotTriggerUpdateInput, BotUpdateInput,
    BotWakeEvent,
};
use mt_plugin_bots::workspaces::Purposes;

use crate::actions::BotsAction;
use crate::events::{BotThreadNotice, BotThreadNoticeKind, BotsExternalEvent, BotsViewEvent, ThreadActivity};
use crate::forms::{
    automation_template_choices, classify_thread_activity_transition, iso_from_epoch_ms,
    parse_attachment_paths, validate_avatar_value, validate_draft, validate_effort_for_agent,
    validate_permission, AutomationDraft, AutomationTemplateChoice, BotWorker, CreateBotDraft,
    DeleteBotModal, ItemEditDraft, LookAroundState, SnoozePreset, SuggestionRow, TakeoverDraft,
    TIDY_UP_PROMPT, TIDY_UP_SCHEDULE_EXPR, TIDY_UP_TITLE,
};
use crate::model::{
    diff_profile_draft, filter_bot_skills, handoffs_for_bot, is_item_closed, is_item_snoozed,
    parse_bot_avatar, parse_mcp_json_import, slugify_skill_name, validate_bot_trigger_draft,
    validate_mcp_form, validate_memory_note_name, validate_skill_slug, BotItemFilter,
    BotTriggerDraft, McpFormDraft, McpJsonImportResult, ParsedBotAvatar, ParsedMcpImportServer,
    ProfileDraft, PurposeDrafts,
};
use crate::state::BotsUiState;

impl BotsUiState {
    fn selected_bot_id_or_err(&self) -> Result<String, String> {
        self.selected_bot().map(|b| b.id.clone()).ok_or_else(|| "No bot selected.".into())
    }

    // ------------------------------------------------------------ events

    pub fn take_events(&mut self) -> Vec<BotsViewEvent> { std::mem::take(&mut self.events_out) }
    pub fn emit_event(&mut self, event: BotsViewEvent) { self.events_out.push(event); }
    pub fn take_thread_notices(&mut self) -> Vec<BotThreadNotice> { std::mem::take(&mut self.thread_notices) }

    pub fn thread_activity_for(&self, _bot_id: &str, session: &BotSessionRecord) -> ThreadActivity {
        self.thread_activity.get(&session.id).or_else(|| self.thread_activity.get(&session.session_id)).cloned().unwrap_or_default()
    }

    pub fn thread_activity_by_id(&self, session_id: &str) -> ThreadActivity {
        self.thread_activity.get(session_id).cloned().unwrap_or_default()
    }

    pub fn set_workers(&mut self, workers: Vec<BotWorker>) {
        self.workers = workers.into_iter().filter(|w| !crate::forms::is_cancelled_worker_status(&w.status)).collect();
    }

    pub fn set_thread_activity(&mut self, bot_id: &str, session_id: &str, working: bool, attention: bool) {
        self.set_thread_activity_with(bot_id, session_id, working, attention, true);
    }

    pub fn set_thread_activity_with(&mut self, bot_id: &str, session_id: &str, working: bool, attention: bool, announce: bool) {
        let prev = self.thread_activity.get(session_id).cloned().unwrap_or_default();
        let next = ThreadActivity { working, attention };
        self.thread_activity.insert(session_id.to_string(), next.clone());
        let notice = classify_thread_activity_transition(&prev, &next);
        if let Some(kind) = notice {
            if announce {
                let body = match kind {
                    BotThreadNoticeKind::NeedsInput => "Waiting on your answer.",
                    BotThreadNoticeKind::Done => "Finished its turn.",
                };
                self.thread_notices.push(BotThreadNotice { bot_id: bot_id.into(), session_id: session_id.into(), kind, body });
            }
        }
        let emit_working = match notice {
            Some(BotThreadNoticeKind::NeedsInput) => Some(working || prev.working),
            Some(BotThreadNoticeKind::Done) => Some(false),
            None if working && !prev.working => Some(true),
            None => None,
        };
        if let Some(working) = emit_working {
            self.events_out.push(BotsViewEvent::ThreadActivity { bot_id: bot_id.into(), session_id: session_id.into(), working });
        }
    }

    pub fn pending_wakes_for(&self, session_id: &str) -> usize {
        self.pending_wakes.iter().filter(|w| w.session_id == session_id).count()
    }

    pub fn clear_pending_wakes(&mut self, session_id: &str) -> usize {
        let before = self.pending_wakes.len();
        self.pending_wakes.retain(|w| w.session_id != session_id);
        before - self.pending_wakes.len()
    }

    pub fn take_pending_wakes(&mut self, session_id: &str) -> Vec<BotWakeEvent> {
        let (out, rest) = self.pending_wakes.drain(..).partition(|w| w.session_id == session_id);
        self.pending_wakes = rest;
        out
    }

    pub fn is_automation_progress_active(&self, automation_id: &str) -> bool {
        self.automation_progress.iter().rev().find(|p| p.automation_id == automation_id)
            .is_some_and(|p| !BotsExternalEvent::is_terminal_progress(p))
    }

    pub fn active_progress(&self, bot_id: Option<&str>) -> Option<&BotAutomationProgressEvent> {
        let mut seen = HashSet::new();
        self.automation_progress.iter().rev()
            .find(|p| bot_id.is_none_or(|id| p.bot_id == id) && seen.insert(p.automation_id.as_str()) && !BotsExternalEvent::is_terminal_progress(p))
    }

    pub fn latest_progress(&self, bot_id: Option<&str>) -> Option<&BotAutomationProgressEvent> {
        self.automation_progress.iter().rev().find(|p| bot_id.is_none_or(|id| p.bot_id == id))
    }

    pub fn apply_external_event(&mut self, event: BotsExternalEvent, now_ms: u64) -> Vec<BotsAction> {
        match event {
            BotsExternalEvent::Changed { reason } if reason == "workspaces_updated" => {
                self.apply_external_event(BotsExternalEvent::WorkspacesUpdated, now_ms)
            }
            BotsExternalEvent::Changed { .. } => vec![BotsAction::Refresh],
            BotsExternalEvent::WorkspacesUpdated => {
                self.workspaces_dirty = true;
                self.notice = Some("Workspace purposes updated.".into());
                self.selected_bot_id.clone().map(|bot_id| BotsAction::LoadProfile { bot_id }).into_iter().collect()
            }
            BotsExternalEvent::Wake(wake) => {
                if !wake.delivered { self.pending_wakes.push(wake); }
                vec![BotsAction::Refresh]
            }
            BotsExternalEvent::AutomationProgress(progress) => {
                self.automation_progress.push(progress.clone());
                if self.automation_progress.len() > 50 {
                    let drop_n = self.automation_progress.len() - 50;
                    self.automation_progress.drain(0..drop_n);
                }
                if BotsExternalEvent::is_terminal_progress(&progress) {
                    let label = if matches!(progress.phase, BotAutomationProgressPhase::Finished) {
                        "Automation run finished."
                    } else {
                        "Automation run failed."
                    };
                    let suffix = progress.status_line.as_deref().map(|s| format!(" {s}")).unwrap_or_default();
                    self.notice = Some(format!("{label}{suffix}"));
                    vec![BotsAction::Refresh]
                } else {
                    Vec::new()
                }
            }
            BotsExternalEvent::ThreadActivity { bot_id, session_id, working, attention, announce } => {
                self.set_thread_activity_with(&bot_id, &session_id, working, attention, announce);
                Vec::new()
            }
            BotsExternalEvent::ModelCatalog { agent, models } => { self.model_catalog_loading.remove(&agent); self.model_catalogs.insert(agent, models); Vec::new() }
        }
    }

    // ------------------------------------------------------------ create / edit / delete

    pub fn open_create_modal(&mut self) {
        self.create_open = true;
        self.create_draft = CreateBotDraft::default();
        self.create_avatar_status = None;
        self.create_avatar_error = false;
        self.create_avatar_undo = None;
        if let Some(tpl) = self.snapshot.templates.first().cloned() { self.create_draft.apply_template(&tpl); }
        if !self.available_agents.is_empty() && !self.available_agents.contains(&self.create_draft.agent) {
            self.create_draft.agent = self.available_agents[0];
        }
    }

    pub fn set_known_projects(&mut self, projects: Vec<BotLinkedProject>) { self.known_projects = projects; }

    pub fn set_available_agents(&mut self, agents: Vec<BotAgent>) {
        self.available_agents = [BotAgent::Pi, BotAgent::Claude, BotAgent::Codex]
            .into_iter().filter(|a| agents.contains(a)).collect();
    }

    pub fn open_create_modal_with_projects(&mut self, projects: Vec<BotLinkedProject>) {
        self.set_known_projects(projects);
        self.open_create_modal();
    }

    pub fn apply_create_avatar_upload(&mut self, result: Result<String, String>) {
        match result {
            Ok(url) => {
                self.create_avatar_undo = Some(self.create_draft.avatar.clone());
                self.create_draft.avatar = url;
                self.create_avatar_status = Some("Custom picture ready".into());
                self.create_avatar_error = false;
            }
            Err(err) => { self.create_avatar_status = Some(err); self.create_avatar_error = true; }
        }
    }

    pub fn undo_create_avatar(&mut self) -> bool {
        let Some(prev) = self.create_avatar_undo.take() else { return false; };
        self.create_draft.avatar = prev;
        self.create_avatar_status = None;
        self.create_avatar_error = false;
        true
    }

    pub fn remove_create_avatar(&mut self) -> bool {
        if !matches!(parse_bot_avatar(&self.create_draft.avatar), Some(ParsedBotAvatar::Upload(_))) { return false; }
        self.create_draft.avatar = "mascot:A1".into();
        self.create_avatar_undo = None;
        self.create_avatar_status = None;
        self.create_avatar_error = false;
        true
    }

    pub fn apply_edit_avatar_upload(&mut self, result: Result<String, String>) -> Option<Result<String, String>> {
        match result.and_then(|u| validate_avatar_value(&u)) {
            Ok(valid) => {
                self.edit_avatar_status = Some("Custom picture ready".into());
                self.edit_avatar_error = false;
                Some(Ok(valid))
            }
            Err(err) => { self.edit_avatar_status = Some(err); self.edit_avatar_error = true; None }
        }
    }

    pub fn undo_edit_avatar(&mut self) -> Option<String> {
        let prev = self.edit_avatar_undo.take()?;
        self.edit_avatar_status = None;
        self.edit_avatar_error = false;
        Some(prev)
    }

    pub fn remove_edit_avatar(&mut self) -> Option<String> {
        if !self.selected_bot()?.avatar.starts_with("data:image/") { return None; }
        self.edit_avatar_status = None;
        self.edit_avatar_error = false;
        self.edit_avatar_undo = None;
        Some("mascot:A1".into())
    }

    pub fn close_create_modal(&mut self) { self.create_open = false; }

    pub fn submit_create_action(&self) -> Result<BotsAction, String> {
        if self.available_agents.is_empty() { return Err("No agent CLI found on this machine.".into()); }
        self.create_draft.to_action(&self.snapshot.templates)
    }

    pub fn open_delete_modal(&mut self, bot_id: &str) {
        if let Some(bot) = self.snapshot.bots.iter().find(|b| b.id == bot_id) {
            self.delete_modal = Some(DeleteBotModal { bot_id: bot.id.clone(), bot_name: bot.name.clone(), delete_files: false });
        }
    }

    pub fn confirm_delete_action(&mut self) -> Result<BotsAction, String> {
        let modal = self.delete_modal.take().ok_or("No delete confirmation is open.")?;
        Ok(BotsAction::DeleteBot { bot_id: modal.bot_id, delete_files: modal.delete_files })
    }

    pub fn open_edit_modal(&mut self) -> bool {
        let Some(bot) = self.selected_bot().cloned() else { return false; };
        self.edit_draft = ProfileDraft::from_bot(&bot);
        self.edit_avatar_status = None;
        self.edit_avatar_error = false;
        self.edit_avatar_undo = None;
        self.edit_open = true;
        true
    }

    pub fn edit_save_action(&self) -> Result<BotsAction, String> {
        let bot = self.selected_bot().ok_or("No bot selected.")?;
        let _ = validate_permission(&self.edit_draft.permission)?;
        let _ = validate_effort_for_agent(self.edit_draft.agent, &self.edit_draft.effort)?;
        let update = diff_profile_draft(bot, &self.edit_draft)?.ok_or("No profile changes to save.")?;
        Ok(BotsAction::SaveProfile { bot_id: bot.id.clone(), update: Some(update), purposes: Vec::new() })
    }

    pub fn set_bot_avatar_action(&self, bot_id: &str, avatar: &str) -> Result<BotsAction, String> {
        Ok(BotsAction::UpdateBot(BotUpdateInput {
            id: bot_id.to_string(), avatar: Some(validate_avatar_value(avatar)?), ..Default::default()
        }))
    }

    // ------------------------------------------------------------ knowledge / home

    pub fn knowledge_files(&self) -> Vec<(String, String)> {
        let mut out = vec![("SOUL.md".into(), "SOUL.md".into()), ("MEMORY.md".into(), "MEMORY.md".into())];
        if let Some(bundle) = self.profile.as_ref() {
            for note in &bundle.files.memory_notes {
                let rel = if note.path.starts_with("memory/") { note.path.clone() } else { format!("memory/{}", note.path) };
                out.push((rel, note.name.clone()));
            }
        }
        out
    }

    pub fn open_knowledge_file_action(&mut self, rel_path: &str) -> Option<BotsAction> {
        let bot_id = self.selected_bot_id.clone()?;
        self.home_selected = Some(rel_path.to_string());
        self.home_dirty = false;
        self.home_status = None;
        Some(BotsAction::HomeRead { bot_id, rel_path: rel_path.to_string() })
    }

    pub fn refresh_home_action(&self) -> Option<BotsAction> {
        Some(BotsAction::HomeList { bot_id: self.selected_bot_id.clone()?, rel_path: None })
    }

    pub fn save_knowledge_action(&self) -> Result<BotsAction, String> {
        let bot_id = self.selected_bot_id_or_err()?;
        let rel_path = self.home_selected.clone().ok_or("Open a knowledge file first.")?;
        if !self.home_dirty { return Err("No unsaved changes.".into()); }
        Ok(BotsAction::HomeWrite { bot_id, rel_path, content: self.home_draft.clone() })
    }

    pub fn new_memory_note_action(&mut self, name: &str, content: &str) -> Result<(BotsAction, String), String> {
        let bot_id = self.selected_bot_id_or_err()?;
        let file = validate_memory_note_name(name)?;
        let rel = format!("memory/{file}");
        let body = if content.trim().is_empty() { format!("# {}\n\n", file.trim_end_matches(".md")) } else { content.to_string() };
        self.home_selected = Some(rel.clone());
        self.home_draft = body.clone();
        self.home_dirty = true;
        self.home_status = Some(format!("Creating {rel}"));
        Ok((BotsAction::HomeWrite { bot_id, rel_path: rel.clone(), content: body }, rel))
    }

    pub fn delete_knowledge_action(&self, rel_path: &str) -> Result<BotsAction, String> {
        let bot_id = self.selected_bot_id_or_err()?;
        let rel = rel_path.trim();
        if rel == "SOUL.md" || rel == "MEMORY.md" {
            return Err("SOUL.md and MEMORY.md cannot be deleted; clear their contents instead.".into());
        }
        if !rel.starts_with("memory/") || rel.ends_with('/') || rel.contains("..") {
            return Err("Only memory notes under memory/ can be deleted.".into());
        }
        Ok(BotsAction::HomeDelete { bot_id, rel_path: rel.to_string() })
    }

    // ------------------------------------------------------------ items

    pub fn select_item(&mut self, item: &BotItem) {
        if self.selected_item_id.as_deref() == Some(item.id.as_str()) { return; }
        self.selected_item_id = Some(item.id.clone());
        self.item_edit = ItemEditDraft::from_item(item);
    }

    pub fn item_edit_action(&self, item_id: &str) -> Result<BotsAction, String> {
        validate_draft(&self.item_edit)?;
        Ok(BotsAction::UpdateItem(BotItemUpdateInput {
            id: item_id.to_string(), title: Some(self.item_edit.title.trim().to_string()),
            description: Some(self.item_edit.description.clone()), priority: Some(self.item_edit.priority),
            ..Default::default()
        }))
    }

    pub fn item_snooze_preset_action(&self, item_id: &str, preset: SnoozePreset, now_ms: u64) -> BotsAction {
        BotsAction::SnoozeItem { item_id: item_id.to_string(), until_iso: preset.offset_ms().map(|off| iso_from_epoch_ms(now_ms + off)) }
    }

    pub fn item_create_action_with_attachments(
        &self, title: &str, description: &str, priority: Option<BotItemPriority>, attachments_raw: &str,
    ) -> Result<BotsAction, String> {
        let action = self.item_create_action(title, description, priority)?;
        let attachments = parse_attachment_paths(attachments_raw);
        if attachments.is_empty() { return Ok(action); }
        Ok(match action {
            BotsAction::CreateItem(mut input) => { input.attachments = Some(attachments); BotsAction::CreateItem(input) }
            other => other,
        })
    }

    pub fn item_attach_action(&self, item_id: &str, attachments_raw: &str) -> Result<BotsAction, String> {
        let attachments = parse_attachment_paths(attachments_raw);
        if attachments.is_empty() { return Err("Attachment path is required.".into()); }
        Ok(BotsAction::UpdateItem(BotItemUpdateInput { id: item_id.to_string(), attachments: Some(attachments), ..Default::default() }))
    }

    pub fn item_answer_action_full(&self, item_id: &str, answer: &str, hold: bool, attachments_raw: &str) -> Result<BotsAction, String> {
        let answer = answer.trim();
        if answer.is_empty() { return Err("Answer cannot be empty.".into()); }
        Ok(BotsAction::AnswerItem {
            item_id: item_id.to_string(), answer: answer.to_string(), hold,
            attachments: parse_attachment_paths(attachments_raw),
        })
    }

    pub fn item_retry_answer_action(&self, item_id: &str) -> Result<BotsAction, String> {
        let item = self.snapshot.items.iter().find(|i| i.id == item_id).ok_or("Task not found.")?;
        Ok(BotsAction::RetryItemAnswer { bot_id: item.bot_id.clone(), item_id: item_id.to_string() })
    }

    pub fn item_discard_answer_action(&self, item_id: &str) -> Result<BotsAction, String> {
        let item = self.snapshot.items.iter().find(|i| i.id == item_id).ok_or("Task not found.")?;
        Ok(BotsAction::DiscardItemAnswer { bot_id: item.bot_id.clone(), item_id: item_id.to_string() })
    }

    pub fn item_link_action(&self, item_id: &str) -> Result<BotsAction, String> {
        validate_draft(&self.item_link)?;
        let trim_opt = |s: &str| { let t = s.trim(); (!t.is_empty()).then(|| t.to_string()) };
        Ok(BotsAction::LinkItem(BotItemLinkInput {
            item_id: item_id.to_string(), kind: self.item_link.kind,
            r#ref: self.item_link.r#ref.trim().to_string(),
            label: trim_opt(&self.item_link.label), url: trim_opt(&self.item_link.url),
        }))
    }

    pub fn item_unlink_action(&self, item_id: &str, kind: BotItemLinkKind, r#ref: &str) -> BotsAction {
        BotsAction::UnlinkItem { item_id: item_id.to_string(), kind, r#ref: r#ref.to_string() }
    }

    pub fn item_pr_status_action(&self, item_id: &str) -> Result<BotsAction, String> {
        let item = self.snapshot.items.iter().find(|i| i.id == item_id).ok_or("Task not found.")?;
        let pr_ref = item.links.iter().find(|l| l.kind == BotItemLinkKind::PullRequest)
            .map(|l| l.r#ref.clone()).ok_or("Link a pull request first.")?;
        let bot = self.snapshot.bots.iter().find(|b| b.id == item.bot_id).ok_or("Bot not found.")?;
        let repo_path = bot.linked_projects.first().map(|p| p.path.clone())
            .ok_or("Bot has no linked project path to query PR status.")?;
        Ok(BotsAction::ItemPrStatus { item_id: item_id.to_string(), repo_path, pr_ref })
    }

    pub fn item_worker_event(&mut self, item_id: &str, worker_id: &str, action: &str) -> BotsViewEvent {
        let event = BotsViewEvent::WorkerAction { item_id: item_id.into(), worker_id: worker_id.into(), action: action.into() };
        self.events_out.push(event.clone());
        event
    }

    pub fn grouped_items(&self, bot_id: &str, filter: BotItemFilter, now_ms: u64) -> Vec<(String, Vec<BotItem>, usize)> {
        let (mut needs_you, mut working, mut waiting, mut planned, mut snoozed, mut closed) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for item in self.bot_items_for(bot_id, filter, now_ms) {
            if is_item_closed(item.status) { closed.push(item); }
            else if is_item_snoozed(&item, now_ms) { snoozed.push(item); }
            else {
                match item.status {
                    BotItemStatus::NeedsYou => needs_you.push(item),
                    BotItemStatus::Working => working.push(item),
                    BotItemStatus::Waiting => waiting.push(item),
                    BotItemStatus::Planned => planned.push(item),
                    BotItemStatus::Done | BotItemStatus::Canceled => closed.push(item),
                }
            }
        }
        [("needs_you", needs_you), ("working", working), ("waiting", waiting), ("planned", planned), ("snoozed", snoozed), ("closed", closed)]
            .into_iter().filter(|(_, l)| !l.is_empty()).map(|(k, list)| {
                let total_pages = list.len().div_ceil(5).max(1);
                let page = (*self.item_pages.get(k).unwrap_or(&0)).min(total_pages - 1);
                (k.to_string(), list.into_iter().skip(page * 5).take(5).collect(), total_pages)
            }).collect()
    }

    pub fn item_group_page(&self, group: &str) -> usize { *self.item_pages.get(group).unwrap_or(&0) }
    pub fn set_item_group_page(&mut self, group: &str, page: usize) { self.item_pages.insert(group.to_string(), page); }

    // ------------------------------------------------------------ automations

    pub fn automation_templates_for_selected(&self) -> Vec<AutomationTemplateChoice> {
        automation_template_choices(&self.snapshot.templates, self.selected_bot())
    }
    pub fn start_new_automation(&mut self) { self.automation_draft = AutomationDraft::new_for_bot(self.selected_bot()); }
    pub fn start_edit_automation(&mut self, auto: &BotAutomation) { self.automation_draft = AutomationDraft::from_automation(auto, self.selected_bot()); }
    pub fn automation_save_action(&self) -> Result<BotsAction, String> { self.automation_draft.to_action(&self.selected_bot_id_or_err()?) }

    pub fn automation_toggle_action(&self, auto: &BotAutomation) -> BotsAction {
        BotsAction::UpdateAutomation(BotAutomationUpdateInput { id: auto.id.clone(), enabled: Some(!auto.enabled), ..Default::default() })
    }

    pub fn tidy_up_automation(&self) -> Option<&BotAutomation> {
        let bot_id = self.selected_bot_id.as_deref()?;
        self.snapshot.automations.iter().find(|a| a.bot_id == bot_id && a.kind == BotAutomationKind::TidyUp)
    }

    pub fn tidy_up_toggle_action(&self) -> Result<BotsAction, String> {
        let bot_id = self.selected_bot_id_or_err()?;
        if let Some(auto) = self.tidy_up_automation() { return Ok(self.automation_toggle_action(auto)); }
        Ok(BotsAction::CreateAutomation(BotAutomationCreateInput {
            bot_id, title: TIDY_UP_TITLE.into(), prompt: TIDY_UP_PROMPT.into(),
            kind: Some(BotAutomationKind::TidyUp), schedule_kind: BotScheduleKind::Cron,
            schedule_expr: TIDY_UP_SCHEDULE_EXPR.into(), enabled: Some(true),
        }))
    }

    pub fn tidy_up_run_now_action(&self) -> Result<BotsAction, String> {
        let bot_id = self.selected_bot_id_or_err()?;
        Ok(match self.tidy_up_automation() {
            Some(auto) => BotsAction::RunAutomation { automation_id: auto.id.clone() },
            None => BotsAction::TidyUpRunNow { bot_id },
        })
    }

    pub fn open_run_transcript_action(&self, run_id: &str) -> Result<BotsAction, String> {
        Ok(BotsAction::RunTranscriptRead { bot_id: self.selected_bot_id_or_err()?, run_id: run_id.into(), offset: 0, limit: 50 })
    }

    pub fn run_transcript_next_action(&self) -> Option<BotsAction> {
        let t = self.run_transcript.as_ref()?;
        if t.offset + t.lines.len() >= t.total || t.lines.is_empty() { return None; }
        Some(BotsAction::RunTranscriptRead { bot_id: t.bot_id.clone(), run_id: t.run_id.clone(), offset: t.offset + t.lines.len(), limit: t.limit })
    }

    pub fn run_transcript_prev_action(&self) -> Option<BotsAction> {
        let t = self.run_transcript.as_ref()?;
        if t.offset == 0 { return None; }
        Some(BotsAction::RunTranscriptRead { bot_id: t.bot_id.clone(), run_id: t.run_id.clone(), offset: t.offset.saturating_sub(t.limit), limit: t.limit })
    }

    pub fn continue_run_action(&self, run_id: &str) -> Result<BotsAction, String> {
        Ok(BotsAction::RunContinueInChat { bot_id: self.selected_bot_id_or_err()?, run_id: run_id.into(), prompt: None })
    }

    // ------------------------------------------------------------ look around / suggestions / triggers / handoffs

    pub fn ensure_look_around_draft(&mut self) {
        let Some(bot) = self.selected_bot().cloned() else { return };
        if self.look_around.bot_id.as_deref() != Some(bot.id.as_str()) { self.look_around = LookAroundState::from_bot(&bot); }
    }
    pub fn look_around_save_action(&self) -> Result<BotsAction, String> { self.look_around.draft().to_action(&self.selected_bot_id_or_err()?) }
    pub fn look_around_run_now_action(&self) -> Result<BotsAction, String> { Ok(BotsAction::LookAroundRunNow { bot_id: self.selected_bot_id_or_err()? }) }

    pub fn open_suggestions(&self, bot_id: &str) -> Vec<SuggestionRow> {
        let rank = |p: BotItemPriority| match p { BotItemPriority::Urgent => 0u8, BotItemPriority::High => 1, BotItemPriority::Normal => 2, BotItemPriority::Low => 3 };
        let mut filtered: Vec<&BotSuggestion> = self.snapshot.suggestions.iter()
            .filter(|s| s.bot_id == bot_id && s.status == BotSuggestionStatus::Open).collect();
        filtered.sort_by(|a, b| rank(a.priority).cmp(&rank(b.priority)).then_with(|| b.created_at.cmp(&a.created_at)).then_with(|| a.id.cmp(&b.id)));
        filtered.into_iter().map(|s| SuggestionRow {
            id: s.id.clone(), bot_id: s.bot_id.clone(), title: s.title.clone(), rationale: s.rationale.clone(), priority: s.priority,
        }).collect()
    }

    pub fn suggestion_start_action(&self, suggestion_id: &str) -> Result<BotsAction, String> {
        Ok(BotsAction::SuggestionStart { bot_id: self.selected_bot_id_or_err()?, suggestion_id: suggestion_id.into() })
    }
    pub fn suggestion_dismiss_action(&self, suggestion_id: &str) -> Result<BotsAction, String> {
        Ok(BotsAction::SuggestionDismiss { bot_id: self.selected_bot_id_or_err()?, suggestion_id: suggestion_id.into() })
    }

    pub fn start_edit_trigger(&mut self, trigger: &BotTrigger) {
        self.trigger_edit_id = Some(trigger.id.clone());
        self.trigger_form = BotTriggerDraft {
            title: trigger.title.clone(), kind: trigger.kind, enabled: trigger.enabled,
            project_path: trigger.project_path.clone().unwrap_or_default(),
            glob_or_pattern: trigger.glob_or_pattern.clone().unwrap_or_default(),
            prompt_template: trigger.prompt_template.clone(), action: trigger.action,
            cooldown: trigger.cooldown_secs.to_string(),
        };
    }

    pub fn clear_trigger_edit(&mut self) {
        self.trigger_edit_id = None;
        self.trigger_form = BotTriggerDraft::default();
    }

    pub fn trigger_submit_action(&self) -> Result<BotsAction, String> {
        let bot_id = self.selected_bot_id_or_err()?;
        let v = validate_bot_trigger_draft(&self.trigger_form)?;
        if let Some(id) = &self.trigger_edit_id {
            Ok(BotsAction::UpdateTrigger(BotTriggerUpdateInput {
                id: id.clone(), title: Some(v.title), kind: Some(v.kind), enabled: Some(v.enabled),
                project_path: Some(v.project_path), glob_or_pattern: Some(v.glob_or_pattern),
                prompt_template: Some(v.prompt_template), action: Some(v.action), cooldown_secs: Some(v.cooldown_secs),
            }))
        } else {
            Ok(BotsAction::CreateTrigger(v.to_create_input(&bot_id)))
        }
    }

    pub fn handoff_action(&self) -> Result<BotsAction, String> { self.handoff.to_action(&self.selected_bot_id_or_err()?) }

    pub fn handoffs_for_selected(&self, direction: &str) -> Vec<BotHandoffRecord> {
        self.selected_bot_id.as_deref().map(|id| handoffs_for_bot(&self.snapshot.handoffs, id, direction)).unwrap_or_default()
    }

    pub fn held_deliveries_for_bot(&self, bot_id: &str) -> Vec<&BotQueuedDelivery> {
        self.snapshot.queued_deliveries.iter().filter(|d| d.bot_id == bot_id && d.held_by_owner).collect()
    }

    pub fn queued_deliveries_for_session(&self, session_id: &str) -> Vec<&BotQueuedDelivery> {
        self.snapshot.queued_deliveries.iter().filter(|d| d.session_id == session_id && !d.held_by_owner).collect()
    }

    pub fn release_held_action(&self) -> Result<BotsAction, String> { Ok(BotsAction::ReleaseHeldAnswers { bot_id: self.selected_bot_id_or_err()? }) }
    pub fn clear_held_action(&self) -> Result<BotsAction, String> { Ok(BotsAction::ClearHeldAnswers { bot_id: self.selected_bot_id_or_err()? }) }
    pub fn clear_usage_limit_action(&self, target_id: &str) -> BotsAction { BotsAction::ClearUsageLimit { target_id: target_id.into() } }

    // ------------------------------------------------------------ MCP & Skills

    pub fn mcp_save_action(&self) -> Result<BotsAction, String> {
        let mut input = validate_mcp_form(&self.selected_bot_id_or_err()?, &self.mcp_form)?;
        if !self.mcp_remove_secret_keys.is_empty() { input.remove_secret_keys = Some(self.mcp_remove_secret_keys.clone()); }
        Ok(BotsAction::McpUpsert(input))
    }

    pub fn mcp_discover_action(&self) -> BotsAction { BotsAction::ToolsDiscoverLocal }
    pub fn mcp_import_preview(&self) -> McpJsonImportResult { parse_mcp_json_import(&self.mcp_import_raw) }

    pub fn mcp_import_candidate_action(&self, c: &LocalMcpServerCandidate) -> Result<BotsAction, String> {
        let draft = McpFormDraft {
            name: c.name.clone(), transport: c.transport, url: c.url.clone().unwrap_or_default(),
            command: c.command.clone().unwrap_or_default(), args: c.args.join(" "), enabled: true, ..Default::default()
        };
        validate_mcp_form(&self.selected_bot_id_or_err()?, &draft).map(BotsAction::McpUpsert)
    }

    pub fn mcp_import_apply_action(&self, s: &ParsedMcpImportServer) -> Result<BotsAction, String> {
        let draft = McpFormDraft {
            name: s.name.clone(), transport: s.transport, url: s.url.clone().unwrap_or_default(),
            command: s.command.clone().unwrap_or_default(), args: s.args.join(" "), enabled: s.enabled,
            headers: s.headers.clone(), env: s.env.clone(), replace_secrets: true,
        };
        validate_mcp_form(&self.selected_bot_id_or_err()?, &draft).map(BotsAction::McpUpsert)
    }

    pub fn mcp_secret_row_action(&self, s: &BotMcpServerSummary, key: &str) -> Result<BotsAction, String> {
        let draft = McpFormDraft {
            name: s.name.clone(), transport: s.transport, url: s.url.clone().unwrap_or_default(),
            command: s.command.clone().unwrap_or_default(), args: s.args.join(" "), enabled: s.enabled, ..Default::default()
        };
        let mut input = validate_mcp_form(&self.selected_bot_id_or_err()?, &draft)?;
        let mut keys = self.mcp_remove_secret_keys.clone();
        if !keys.iter().any(|k| k == key) { keys.push(key.to_string()); }
        input.remove_secret_keys = Some(keys);
        Ok(BotsAction::McpUpsert(input))
    }

    pub fn filtered_skills(&self) -> Vec<BotSkillSummary> { filter_bot_skills(&self.skills, self.skill_scope, &self.skill_search) }

    pub fn skill_reader_action(&self, skill: &BotSkillSummary) -> Result<BotsAction, String> {
        Ok(BotsAction::SkillRead {
            bot_id: self.selected_bot_id_or_err()?, scope: skill.scope,
            slug: skill.slug.clone(), source_path: skill.source_path.clone(),
        })
    }

    pub fn skill_editor_action(&self) -> Result<BotsAction, String> {
        let bot_id = self.selected_bot_id_or_err()?;
        let slug = validate_skill_slug(&self.skill_form.slug)?;
        let (body, display, desc) = (self.skill_form.markdown.trim(), self.skill_form.display_name.trim(), self.skill_form.description.trim());
        if body.is_empty() && display.is_empty() && desc.is_empty() { return Err("SKILL.md content is required.".into()); }
        let markdown = if body.starts_with("---") && body.lines().skip(1).any(|l| l.trim() == "---") {
            body.to_string()
        } else {
            let name = if display.is_empty() { slug.as_str() } else { display };
            let mut out = String::new();
            if !display.is_empty() || !desc.is_empty() {
                out.push_str(&format!("---\nname: {name}\n"));
                if !desc.is_empty() { out.push_str(&format!("description: {desc}\n")); }
                out.push_str("---\n\n");
            }
            if body.is_empty() { out.push_str(&format!("# {name}\n\n")); }
            else if body.starts_with("# ") { out.push_str(body); }
            else { out.push_str(&format!("# {name}\n\n{body}")); }
            out
        };
        Ok(BotsAction::SkillUpsert(BotSkillUpsertInput { bot_id, slug, markdown, enabled: Some(true) }))
    }

    pub fn skill_slug_from_name(&self) -> String {
        if self.skill_form.display_name.trim().is_empty() { self.skill_form.slug.clone() }
        else { slugify_skill_name(&self.skill_form.display_name) }
    }

    pub fn skill_copy_action(&self, skill: &BotSkillSummary) -> Result<BotsAction, String> {
        let target_bot = if self.skill_copy_target_bot.trim().is_empty() {
            self.selected_bot_id.clone().ok_or("No bot selected.")?
        } else {
            self.skill_copy_target_bot.clone()
        };
        if !self.snapshot.bots.iter().any(|b| b.id == target_bot) { return Err("Target bot not found.".into()); }
        if skill.scope == BotSkillScope::Bot {
            return Err("Bot-scope skills cannot be copied to another bot; use a project or global skill.".into());
        }
        let target_slug = self.skill_copy_target_slug.trim();
        if !target_slug.is_empty() { let _ = validate_skill_slug(target_slug)?; }
        Ok(BotsAction::SkillCopyToBot(BotSkillCopyInput {
            bot_id: target_bot, source_scope: skill.scope, source_slug: skill.slug.clone(),
            source_path: skill.source_path.clone(), target_slug: (!target_slug.is_empty()).then(|| target_slug.to_string()),
        }))
    }

    // ------------------------------------------------------------ export / takeover / workers / misc

    pub fn archive_export_scan_action(&self, bot_id: &str) -> BotsAction {
        BotsAction::ArchiveScan { bot_id: bot_id.into(), include_memory: self.archive_export.include_memory }
    }

    pub fn archive_export_action(&self) -> Result<BotsAction, String> {
        let bot_id = self.selected_bot_id_or_err()?;
        let scan = self.export_scan.as_ref().ok_or("Run the archive secret scan before exporting.")?;
        if !scan.clean {
            return Err(format!("Secret scan found {} issue(s); redact or exclude those files before exporting.", scan.findings.len().max(1)));
        }
        crate::actions::archive_export_action(&bot_id, &self.archive_export.dest_path, self.archive_export.include_memory, &self.archive_export.setup_note)
    }

    pub fn default_export_path(&self, bot: &BotRecord) -> String {
        let safe = bot.name.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "-");
        let base = std::path::Path::new(&bot.home_path).parent()
            .map(std::path::Path::to_path_buf).unwrap_or_else(|| std::path::PathBuf::from(&bot.home_path));
        base.join(format!("{safe}.mtbot.zip")).to_string_lossy().into_owned()
    }

    pub fn open_takeover_draft(&mut self, project_path: &str) {
        let bot_id = self.selected_bot_id.clone().or_else(|| self.snapshot.bots.first().map(|b| b.id.clone())).unwrap_or_default();
        self.takeover = Some(TakeoverDraft { bot_id, project_path: project_path.into(), ..Default::default() });
    }

    pub fn open_takeover_draft_with_context(&mut self, project_path: &str, project_name: Option<&str>, source_tab_id: Option<&str>) {
        self.open_takeover_draft(project_path);
        if let Some(t) = self.takeover.as_mut() {
            t.project_name = project_name.map(str::to_string);
            t.source_tab_id = source_tab_id.map(str::to_string);
        }
    }

    pub fn takeover_action(&self) -> Result<BotsAction, String> {
        self.takeover.as_ref().ok_or("No handoff is open.")?.to_action()
    }

    pub fn workers_for_bot(&self, bot_id: &str) -> Vec<BotWorker> {
        crate::projection::filter_non_cancelled_workers(&self.workers, bot_id)
    }

    pub fn sidebar_workers_for_bot(&self, bot_id: &str) -> Vec<BotWorker> {
        self.snapshot.bots.iter().find(|b| b.id == bot_id)
            .map(|bot| crate::projection::project_sidebar_workers(bot, &self.workers)).unwrap_or_default()
    }

    pub fn active_worker_count_for_bot(&self, bot_id: &str) -> usize {
        if !self.snapshot.bots.iter().find(|b| b.id == bot_id).is_some_and(|b| !b.sessions.is_empty()) { return 0; }
        self.workers.iter().filter(|w| w.bot_id == bot_id && matches!(w.status.as_str(), "running" | "waiting_answer")).count()
    }

    pub fn observability_rows(&self) -> Vec<BotObservabilityBotRow> {
        let Some(summary) = self.observability.as_ref() else { return Vec::new(); };
        match self.obs_bot_filter.as_deref() {
            Some(id) => summary.per_bot.iter().filter(|r| r.bot_id == id).cloned().collect(),
            None => summary.per_bot.clone(),
        }
    }

    pub fn apply_pr_status(&mut self, item_id: &str, status: Option<BotPrStatus>) { self.item_pr_status.insert(item_id.into(), status); }
    pub fn apply_home_entries(&mut self, entries: Vec<BotHomeEntry>) { self.home_files = entries; }

    pub fn apply_run_continue_result(&mut self, result: &BotRunContinueInChatResult, run_id: &str) {
        let (bot_id, session_id) = (result.session.bot_id.clone(), result.session.id.clone());
        self.events_out.push(BotsViewEvent::ContinueInChat {
            bot_id: bot_id.clone(), session_id: session_id.clone(), run_id: run_id.into(), text: None,
        });
        self.events_out.push(BotsViewEvent::OpenBotChat { bot_id, session_id });
    }

    pub fn apply_suggestion_start(&mut self, result: &BotSuggestionStartResult) {
        self.notice = Some(format!("Started suggestion: {}", result.suggestion.title));
        if let Some(session_id) = result.session_id.clone() {
            self.events_out.push(BotsViewEvent::OpenBotChat { bot_id: result.item.bot_id.clone(), session_id });
        }
    }

    pub fn begin_home_write(&mut self, rel_path: &str) {
        self.home_selected = Some(rel_path.into());
        self.home_dirty = false;
        self.home_status = Some(format!("Saved {rel_path}"));
    }

    pub fn sync_purposes_from_profile(&mut self) {
        let Some(bot) = self.selected_bot().cloned() else { return };
        if let Some(bundle) = self.profile.as_mut() {
            if bundle.purpose_drafts.values.is_empty() {
                bundle.purpose_drafts = PurposeDrafts::from_purposes(&bot, &Purposes::default());
            }
        }
    }

    pub fn needs_you_event_check(&mut self) {}
}
