//! Look-around sessions and Up next suggestions.

use crate::*;

impl BotsService {
    pub fn update_look_around(&self, input: BotLookAroundUpdateInput) -> Result<BotRecord, String> {
        let now = now_ms();
        let updated = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner.bots.iter_mut().find(|b| b.id == input.bot_id)
                .ok_or_else(|| format!("bot not found: {}", input.bot_id))?;
            let mut next_cfg = bot.look_around.clone();
            if let Some(v) = input.enabled { next_cfg.enabled = v; }
            if let Some(v) = input.every_hours { next_cfg.every_hours = v; }
            if let Some(v) = input.start_hour { next_cfg.start_hour = v; }
            if let Some(v) = input.end_hour { next_cfg.end_hour = v; }
            if let Some(v) = input.weekdays_only { next_cfg.weekdays_only = v; }
            next_cfg.validate()?;
            bot.look_around = next_cfg;
            bot.updated_at = now;
            let cloned = bot.clone();
            self.persist_registry_locked(&inner)?;
            cloned
        };
        self.emit_changed("bot_look_around_updated");
        Ok(updated)
    }

    pub fn run_look_around_now(self: &Arc<Self>, bot_id: &str) -> Result<BotAutomationRun, String> {
        if !self.is_enabled() { return Err("bots plugin is disabled".into()); }
        let (run, dispatch) = scheduler::prepare_manual_look_around(self, bot_id, now_ms())?;
        scheduler::spawn_execution(Arc::clone(self), dispatch);
        Ok(run)
    }

    pub fn record_suggestion(
        &self, bot_id: &str, input: look_around::RecordSuggestionInput,
    ) -> Result<look_around::RecordSuggestionResult, String> {
        let (home, now) = (self.bot_home_path(bot_id)?, now_ms());
        let mut store = look_around::SuggestionStore::open(&home);
        let _ = store.prune_expired(now);
        let outcome = store.record_suggestion(input, now)?;
        if matches!(outcome, look_around::RecordSuggestionResult::Added(_)) {
            self.emit_changed("bot_suggestion_created");
        }
        Ok(outcome)
    }

    pub fn start_suggestion(&self, bot_id: &str, suggestion_id: &str) -> Result<BotSuggestionStartResult, String> {
        let (home, now) = (self.bot_home_path(bot_id)?, now_ms());
        let mut store = look_around::SuggestionStore::open(&home);
        let existing = store.get(suggestion_id).cloned()
            .ok_or_else(|| format!("suggestion not found: {suggestion_id}"))?;
        if existing.status != look_around::BotSuggestionStatus::Open {
            return Err(format!("suggestion {suggestion_id} is not open (status: {:?})", existing.status));
        }
        let target_session_id = {
            let bot = self.get_bot(bot_id).ok_or_else(|| format!("bot not found: {bot_id}"))?;
            bot.active_session_id
                .or_else(|| bot.sessions.first().map(|s| s.id.clone()))
                .map(Ok)
                .unwrap_or_else(|| self.session_create(bot_id, Some(existing.title.clone()), None).map(|s| s.id))?
        };
        let mut desc = existing.rationale.clone();
        if let Some(proj) = existing.project_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !desc.is_empty() { desc.push_str("\n\n"); }
            desc.push_str(&format!("Project: {proj}"));
        }
        let item = self.create_item(BotItemCreateInput {
            bot_id: bot_id.into(), session_id: Some(target_session_id.clone()),
            title: existing.title.clone(), description: Some(desc),
            status: Some(BotItemStatus::Working), priority: Some(existing.priority),
            question: None, artifacts: None, kind: Some(BotItemKind::Task), attachments: None,
        })?;
        let suggestion = store.start_suggestion(suggestion_id, &item.id, now)?;
        let project_line = existing.project_path.as_deref().map(|p| format!("\nProject: {p}")).unwrap_or_default();
        let wake_prompt = format!(
            "The owner approved your Look around suggestion and promoted it to a Working item.\n\nItem ID: {}\nTitle: {}{project_line}\nRationale: {}\n\nBegin working on this item and report progress via `mt-bot item update`.",
            item.id, existing.title, existing.rationale
        );
        let delivered = self.deliver_or_queue(
            bot_id, &target_session_id, BotDeliveryKind::Takeover, Some(item.id.clone()), wake_prompt.clone(), false,
        );
        self.emit_wake(BotWakeEvent {
            bot_id: bot_id.into(), session_id: target_session_id.clone(), item_id: item.id.clone(),
            prompt: wake_prompt, delivered,
        });
        self.emit_changed("bot_suggestion_started");
        Ok(BotSuggestionStartResult { suggestion, item, session_id: Some(target_session_id), delivered })
    }

    pub fn dismiss_suggestion(&self, bot_id: &str, suggestion_id: &str) -> Result<look_around::BotSuggestion, String> {
        let mut store = look_around::SuggestionStore::open(self.bot_home_path(bot_id)?);
        let dismissed = store.dismiss_suggestion(suggestion_id, now_ms())?;
        self.emit_changed("bot_suggestion_dismissed");
        Ok(dismissed)
    }
}
