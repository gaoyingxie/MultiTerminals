//! Lifecycle, persisted state and shared getters.

use crate::*;

impl BotsService {
    pub(crate) fn bot_cmd(&self) -> String { format!("node \"{}\"", self.mt_bot_script.display()) }

    pub(crate) fn persist_registry_locked(&self, inner: &BotsInner) -> Result<(), String> {
        self.store.save_registry(&BotRegistryFile {
            version: inner.preserved.registry_version.max(BOTS_STORE_VERSION),
            bots: inner.bots.clone(),
            preserved_bots: inner.preserved.registry_preserved_bots.clone(),
            extra: inner.preserved.registry_extra.clone(),
        })
    }

    pub(crate) fn persist_items_locked(&self, inner: &BotsInner) -> Result<(), String> {
        self.store.save_items(&BotItemsFile {
            version: inner.preserved.items_version.max(BOTS_STORE_VERSION),
            items: inner.items.clone(),
            preserved_items: inner.preserved.items_preserved.clone(),
            extra: inner.preserved.items_extra.clone(),
        })
    }

    pub(crate) fn persist_automations_locked(&self, inner: &BotsInner) -> Result<(), String> {
        self.store.save_automations(&BotAutomationsFile {
            version: inner.preserved.automations_version.max(BOTS_STORE_VERSION),
            automations: inner.automations.clone(),
            runs: inner.runs.clone(),
            preserved_automations: inner.preserved.automations_preserved.clone(),
            preserved_runs: inner.preserved.runs_preserved.clone(),
            extra: inner.preserved.automations_extra.clone(),
        })
    }

    pub(crate) fn persist_handoffs_locked(&self, inner: &BotsInner) -> Result<(), String> {
        handoff::save_handoffs(self.store.bots_dir(), &BotHandoffsFile {
            version: inner.preserved.handoffs_version.max(BOTS_STORE_VERSION),
            handoffs: inner.handoffs.clone(),
            preserved_handoffs: inner.preserved.handoffs_preserved.clone(),
            extra: inner.preserved.handoffs_extra.clone(),
        })
    }

    pub(crate) fn persist_triggers_locked(&self, inner: &BotsInner) -> Result<(), String> {
        self.store.save_triggers(&BotTriggersFile {
            version: inner.preserved.triggers_version.max(BOTS_STORE_VERSION),
            triggers: inner.triggers.clone(),
            preserved_triggers: inner.preserved.triggers_preserved.clone(),
            extra: inner.preserved.triggers_extra.clone(),
        })
    }

    pub(crate) fn persist_runtime_state_locked(&self, inner: &BotsInner) -> Result<(), String> {
        delivery_queue::save_runtime_state(self.store.bots_dir(), &BotRuntimeStateFile {
            version: BOTS_STORE_VERSION,
            queued_deliveries: inner.delivery_queue.entries().to_vec(),
            usage_limits: inner.usage_limits.list(),
        })
    }

    fn emit_event<T: serde::Serialize>(&self, event_name: &str, payload: T) {
        if self.is_enabled() {
            if let Ok(val) = serde_json::to_value(payload) {
                mt_host::host_spi::emit_plugin_event("bots", event_name, val);
            }
        }
    }

    pub fn emit_changed(&self, reason: &str) {
        self.emit_event("changed", BotChangedEvent { reason: reason.into() });
    }
    pub(crate) fn emit_wake(&self, event: BotWakeEvent) { self.emit_event("wake", event); }
    pub(crate) fn emit_automation_progress(&self, event: BotAutomationProgressEvent) {
        self.emit_event("automation-progress", event);
    }

    pub fn snapshot(&self) -> BotSnapshot {
        let now = now_ms();
        let mut inner = self.inner.lock_or_recover();
        if sweep_expired_snoozes_locked(&mut inner.items, now) > 0 {
            let _ = self.persist_items_locked(&inner);
        }
        let needs_you_count = inner.items.iter()
            .filter(|i| i.status == BotItemStatus::NeedsYou && !is_item_snoozed_at(i, now)).count();
        let mut suggestions = Vec::new();
        for bot in &inner.bots {
            let home = Path::new(&bot.home_path);
            if home.is_dir() {
                suggestions.extend(look_around::SuggestionStore::open(home).list_all().iter().cloned());
            }
        }
        suggestions.sort_by_key(|s| std::cmp::Reverse(s.created_at));
        let bots: Vec<_> = inner.bots.clone().into_iter().map(|mut b| { b.normalize_runtime_fields(); b }).collect();
        let (items, automations, runs, handoffs, queued_deliveries, usage_limits, triggers) = (
            inner.items.clone(), inner.automations.clone(), inner.runs.clone(), inner.handoffs.clone(),
            inner.delivery_queue.entries().to_vec(), inner.usage_limits.list(), inner.triggers.clone(),
        );
        drop(inner);
        let memory_history = bots.iter().filter_map(|bot| {
            let list = memory_history::list_memory_history(self.store.bots_dir(), &bot.id).unwrap_or_default();
            (!list.is_empty()).then(|| (bot.id.clone(), list))
        }).collect();
        let groups = self.group_extension().map(|ext| ext.list_groups_json()).unwrap_or_default();
        BotSnapshot {
            bots, items, automations, runs, handoffs, suggestions, groups,
            queued_deliveries, usage_limits, templates: templates::builtin_templates(), triggers, needs_you_count, memory_history,
        }
    }

    pub fn get_bot(&self, bot_id: &str) -> Option<BotRecord> {
        self.inner.lock_or_recover().bots.iter().find(|b| b.id == bot_id).cloned()
            .map(|mut b| { b.normalize_runtime_fields(); b })
    }

    pub fn get_item(&self, item_id: &str) -> Option<BotItem> {
        let now = now_ms();
        let mut inner = self.inner.lock_or_recover();
        if sweep_expired_snoozes_locked(&mut inner.items, now) > 0 { let _ = self.persist_items_locked(&inner); }
        inner.items.iter().find(|i| i.id == item_id).cloned()
    }

    pub fn get_automation(&self, automation_id: &str) -> Option<BotAutomation> {
        self.inner.lock_or_recover().automations.iter().find(|a| a.id == automation_id).cloned()
    }

    pub fn list_items_for_bot(&self, bot_id: &str, status: Option<BotItemStatus>) -> Vec<BotItem> {
        let now = now_ms();
        let mut inner = self.inner.lock_or_recover();
        if sweep_expired_snoozes_locked(&mut inner.items, now) > 0 { let _ = self.persist_items_locked(&inner); }
        inner.items.iter().filter(|i| i.bot_id == bot_id && status.is_none_or(|s| i.status == s)).cloned().collect()
    }

    pub fn list_automations_for_bot(&self, bot_id: &str) -> Vec<BotAutomation> {
        self.inner.lock_or_recover().automations.iter().filter(|a| a.bot_id == bot_id).cloned().collect()
    }

    pub fn validate_item_belongs_to_bot(&self, bot_id: &str, item_id: &str) -> Result<(), (u16, String)> {
        let inner = self.inner.lock_or_recover();
        let item = inner.items.iter().find(|i| i.id == item_id)
            .ok_or_else(|| (404, format!("item not found: {item_id}")))?;
        if item.bot_id != bot_id { return Err((403, format!("item {item_id} does not belong to bot {bot_id}"))); }
        Ok(())
    }

    pub fn resolve_bot_id_for_session(&self, session_id: &str) -> Option<String> {
        if session_id.trim().is_empty() { return None; }
        self.inner.lock_or_recover().bots.iter()
            .find(|b| b.active_session_id.as_deref() == Some(session_id) || b.sessions.iter().any(|s| s.id == session_id || s.session_id == session_id))
            .map(|b| b.id.clone())
    }

    pub fn env_for_bot_session(&self, bot_id: &str, session_id: &str) -> Vec<(String, String)> {
        self.get_bot(bot_id)
            .map(|bot| preamble::env_for_bot(&bot, session_id, &self.http_url, &self.http_token, &self.mt_bot_script))
            .unwrap_or_default()
    }

    pub fn preamble_for_bot(&self, bot_id: &str, extra_automation_rules: bool) -> Option<String> {
        let (bot, peers) = {
            let inner = self.inner.lock_or_recover();
            (inner.bots.iter().find(|b| b.id == bot_id)?.clone(), inner.bots.clone())
        };
        Some(preamble::build_preamble_with_peers(&bot, &peers, Some(&self.bot_cmd()), extra_automation_rules, false))
    }

    pub fn preamble_for_bot_tab(&self, bot_id: &str, tab_id: &str, extra_automation_rules: bool) -> Option<String> {
        let (bot, peers) = {
            let inner = self.inner.lock_or_recover();
            (inner.bots.iter().find(|b| b.id == bot_id)?.clone(), inner.bots.clone())
        };
        let role = bot.session_role(tab_id);
        Some(preamble::build_preamble_for_role(&bot, &peers, Some(&self.bot_cmd()), role, extra_automation_rules, false))
    }

    #[allow(dead_code)]
    pub fn mt_bot_script_path(&self) -> &Path { &self.mt_bot_script }
    pub fn data_dir(&self) -> &Path { &self.data_dir }

    pub(crate) fn bot_home_path(&self, bot_id: &str) -> Result<PathBuf, String> {
        self.get_bot(bot_id).map(|b| PathBuf::from(b.home_path)).ok_or_else(|| format!("bot not found: {bot_id}"))
    }

    pub fn update_terminal_sessions(&self, bot_id: &str, terminal_session_ids: Vec<String>) -> Result<BotRecord, String> {
        let mut seen = HashSet::new();
        let cleaned: Vec<String> = terminal_session_ids.into_iter().map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && seen.insert(s.clone())).collect();
        let now = now_ms();
        let updated = {
            let mut inner = self.inner.lock_or_recover();
            let bot = inner.bots.iter_mut().find(|b| b.id == bot_id)
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;
            bot.terminal_session_ids = cleaned;
            bot.updated_at = now;
            let cloned = bot.clone();
            self.persist_registry_locked(&inner)?;
            cloned
        };
        self.emit_changed("bot_terminal_sessions_updated");
        Ok(updated)
    }

    pub fn set_group_extension(&self, ext: Arc<dyn BotsGroupExtension>) {
        *self.group_extension.lock_or_recover() = Some(ext);
    }

    pub(crate) fn group_extension(&self) -> Option<Arc<dyn BotsGroupExtension>> {
        self.group_extension.lock_or_recover().clone()
            .or_else(|| (!self.is_test_instance).then(|| GROUP_EXTENSION.get().cloned()).flatten())
    }

    pub fn list_bots(&self) -> Vec<BotRecord> {
        self.inner.lock_or_recover().bots.clone().into_iter().map(|mut b| { b.normalize_runtime_fields(); b }).collect()
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire) && !self.app_shutting_down.load(Ordering::Acquire)
    }

    pub fn set_enabled(self: &Arc<Self>, enabled: bool) {
        if enabled {
            if self.app_shutting_down.load(Ordering::Acquire) { return; }
            self.shutdown_flag.store(false, Ordering::Release);
            if !self.enabled.swap(true, Ordering::AcqRel) {
                {
                    let mut sched = self.scheduler.lock_or_recover();
                    if sched.is_none() {
                        *sched = Some(SchedulerHandle::start(
                            Arc::downgrade(self), Arc::clone(&self.shutdown_flag), Arc::clone(&self.shutdown_wake),
                        ));
                    }
                }
                self.emit_changed("plugin_enabled");
            }
        } else {
            let was = self.enabled.swap(false, Ordering::AcqRel);
            self.shutdown_flag.store(true, Ordering::Release);
            { let (lock, cvar) = &*self.shutdown_wake; let _g = lock.lock_or_recover(); cvar.notify_all(); }
            if let Some(handle) = self.scheduler.lock_or_recover().take() { handle.stop(); }
            if was {
                let mut session_ids: Vec<String> = self.inner.lock_or_recover().bots.iter()
                    .flat_map(|b| b.sessions.iter().map(|s| s.id.clone())).collect();
                session_ids.extend(self.active_run_sessions.lock_or_recover().iter().cloned());
                let mut seen = HashSet::new();
                session_ids.retain(|id| !id.is_empty() && seen.insert(id.clone()));
                abort_sessions_async(session_ids);
            }
        }
    }

    pub fn is_shutting_down(&self) -> bool {
        !self.is_enabled() || self.app_shutting_down.load(Ordering::Relaxed) || self.shutdown_flag.load(Ordering::Relaxed)
    }
}

pub(crate) fn resolve_delivery_session(bot: &BotRecord, stored: &str) -> String {
    let stored = stored.trim();
    if !stored.is_empty() && bot.sessions.iter().any(|s| s.id == stored || s.session_id == stored) {
        return stored.to_string();
    }
    bot.main_session_id_resolved().map(str::to_string)
        .or_else(|| bot.active_session_id.clone().filter(|s| !s.is_empty()))
        .or_else(|| bot.sessions.iter().rev().find(|s| !s.archived).map(|s| s.id.clone()))
        .or_else(|| bot.sessions.last().map(|s| s.id.clone()))
        .unwrap_or_default()
}
