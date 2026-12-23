//! Click-to-target navigation helpers for Bots lists and right-panel rows.

use mt_plugin_bots::types::{
    BotAutomation, BotAutomationRun, BotItem, BotItemLinkKind, BotSessionRecord, BotTrigger,
};

use crate::actions::BotsAction;
use crate::events::BotsViewEvent;
use crate::state::{BotWorkspaceTab, BotsUiState, ProfileSection};

/// Result of resolving a Bots list-row click into a navigation target.
#[derive(Debug, Clone)]
pub enum BotClickTarget {
    /// Open a Bot conversation thread; callers dispatch the contained
    /// `SelectSession` action and the queued `OpenBotChat` event follows.
    Chat(BotsAction),
    /// Open the orchestration worker overlay (the `OpenWorker` event is
    /// already queued on the state).
    Worker,
    /// Select the item and open its detail panel in the Items tab.
    ItemDetail,
}

impl BotsUiState {
    /// Resolve a Bot session record for a worker id, task tab id
    /// (`orch-<worker_id>` / legacy `orch-wrk-<id>`), or conversation id.
    pub fn session_for_worker_or_thread(
        &self,
        bot_id: &str,
        worker_or_thread: &str,
    ) -> Option<BotSessionRecord> {
        let bot = self.snapshot.bots.iter().find(|bot| bot.id == bot_id)?;
        let matches = |session: &BotSessionRecord| {
            crate::projection::session_matches_worker_or_thread(session, worker_or_thread)
        };
        bot.sessions
            .iter()
            .find(|session| !session.archived && matches(session))
            .or_else(|| bot.sessions.iter().find(|session| matches(session)))
            .cloned()
    }

    pub fn selected_item(&self) -> Option<&BotItem> {
        let id = self.selected_item_id.as_deref()?;
        self.snapshot.items.iter().find(|item| item.id == id)
    }

    fn queue_session_open(&mut self, bot_id: &str, session: &BotSessionRecord) -> BotsAction {
        self.select_workspace_tab(BotWorkspaceTab::Chat);
        self.events_out.push(BotsViewEvent::OpenBotChat {
            bot_id: bot_id.to_string(),
            session_id: session.id.clone(),
        });
        BotsAction::SelectSession {
            bot_id: bot_id.to_string(),
            session_id: session.id.clone(),
        }
    }

    /// Click a chat/thread row: switch to Chat, queue `OpenBotChat` for the
    /// thread slot id, and return `SelectSession` for the caller to dispatch.
    pub fn click_session(&mut self, bot_id: &str, session: &BotSessionRecord) -> BotsAction {
        self.queue_session_open(bot_id, session)
    }

    /// Whether `session_id` (record id or conversation alias) is the bot's Main
    /// Coordinator thread, which can never be closed from any UI surface.
    pub fn is_main_thread_session(&self, bot_id: &str, session_id: &str) -> bool {
        self.snapshot
            .bots
            .iter()
            .find(|bot| bot.id == bot_id)
            .is_some_and(|bot| bot.is_main_session(session_id))
    }

    /// Close a non-Main bot thread from a sidebar row x, middle click, thread
    /// tab or our History picker.
    ///
    /// Mirrors the existing thread-tab close path: queue `CloseBotChat` for the
    /// host chat session (thread slot id) and return `DeleteSession` so the
    /// caller can dispatch it through the normal backend snapshot refresh.
    /// Main is rejected before any event is queued and never changes the
    /// selected workspace tab; `None` means nothing was closed. Clicking x or
    /// middle-clicking must not also select/open the thread.
    pub fn close_session_by_id(&mut self, bot_id: &str, session_id: &str) -> Option<BotsAction> {
        let bot = self.snapshot.bots.iter().find(|bot| bot.id == bot_id)?;
        let session = bot
            .sessions
            .iter()
            .find(|session| session.id == session_id || session.session_id == session_id)?;
        if !crate::projection::session_is_closable(bot, session) {
            return None;
        }
        let record_id = session.id.clone();
        self.events_out.push(BotsViewEvent::CloseBotChat {
            session_id: record_id.clone(),
        });
        Some(BotsAction::DeleteSession {
            bot_id: bot_id.to_string(),
            session_id: record_id,
        })
    }

    /// Click a live worker row: prefer its mirrored Bot Task thread; fall back
    /// to the orchestration worker overlay when no thread is mapped yet.
    pub fn click_worker(&mut self, bot_id: &str, worker_id: &str) -> BotClickTarget {
        if let Some(session) = self.session_for_worker_or_thread(bot_id, worker_id) {
            return BotClickTarget::Chat(self.queue_session_open(bot_id, &session));
        }
        self.events_out.push(BotsViewEvent::OpenWorker {
            worker_id: worker_id.to_string(),
        });
        BotClickTarget::Worker
    }

    /// Click an item row: linked worker/thread goes straight to that
    /// conversation (or worker overlay); otherwise open the item detail.
    pub fn click_item(&mut self, item: &BotItem) -> BotClickTarget {
        let bot_id = item.bot_id.clone();
        for link in item
            .links
            .iter()
            .filter(|link| link.kind == BotItemLinkKind::Worker)
        {
            let worker_id = link.r#ref.trim();
            if worker_id.is_empty() {
                continue;
            }
            if let Some(session) = self.session_for_worker_or_thread(&bot_id, worker_id) {
                return BotClickTarget::Chat(self.queue_session_open(&bot_id, &session));
            }
            if self.workers.iter().any(|worker| worker.id == worker_id) {
                self.events_out.push(BotsViewEvent::OpenWorker {
                    worker_id: worker_id.to_string(),
                });
                return BotClickTarget::Worker;
            }
        }
        if let Some(thread_id) = item
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            if let Some(session) = self.session_for_worker_or_thread(&bot_id, thread_id) {
                return BotClickTarget::Chat(self.queue_session_open(&bot_id, &session));
            }
        }
        self.select_item(item);
        self.select_workspace_tab(BotWorkspaceTab::Items);
        BotClickTarget::ItemDetail
    }

    /// Select an automation and open its edit/detail form in the Automations tab.
    pub fn click_automation(&mut self, auto: &BotAutomation) {
        self.select_workspace_tab(BotWorkspaceTab::Automations);
        self.start_edit_automation(auto);
    }

    /// Open a run's transcript/detail and land on the Automations tab.
    pub fn click_run(&mut self, run: &BotAutomationRun) -> BotsAction {
        self.select_workspace_tab(BotWorkspaceTab::Automations);
        BotsAction::RunTranscriptRead {
            bot_id: run.bot_id.clone(),
            run_id: run.id.clone(),
            offset: 0,
            limit: 50,
        }
    }

    /// Quick-access knowledge file (SOUL.md / MEMORY.md): Profile -> Overview.
    pub fn click_knowledge_file(&mut self, rel_path: &str) -> Option<BotsAction> {
        self.select_workspace_tab(BotWorkspaceTab::Profile);
        self.select_profile_section(ProfileSection::Overview);
        self.open_knowledge_file_action(rel_path)
    }

    /// Select a trigger and load its draft into the trigger form.
    pub fn click_trigger(&mut self, trigger: &BotTrigger) {
        self.start_edit_trigger(trigger);
    }

    /// Open a transcript-search hit in its run detail (or automation edit).
    pub fn click_transcript_hit(
        &mut self,
        hit: &mt_plugin_bots::observability::BotTranscriptSearchHit,
    ) -> Option<BotsAction> {
        if let Some(run_id) = hit
            .run_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let bot_id = hit
                .bot_id
                .clone()
                .or_else(|| self.selected_bot_id.clone())?;
            self.close_insights_modal();
            self.select_workspace_tab(BotWorkspaceTab::Automations);
            return Some(BotsAction::RunTranscriptRead {
                bot_id,
                run_id: run_id.to_string(),
                offset: 0,
                limit: 50,
            });
        }
        if let Some(auto_id) = hit
            .automation_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            let auto = self
                .snapshot
                .automations
                .iter()
                .find(|auto| {
                    auto.id == auto_id
                        && hit
                            .bot_id
                            .as_deref()
                            .is_none_or(|bot_id| auto.bot_id == bot_id)
                })
                .cloned()?;
            self.close_insights_modal();
            self.click_automation(&auto);
        }
        None
    }

    /// Drill the Insights modal into one bot's usage row.
    pub fn filter_observability_to_bot(&mut self, bot_id: &str) {
        self.obs_bot_filter = Some(bot_id.to_string());
    }
}
