//! Event triggers and their evaluation.

use crate::*;

impl BotsService {
    pub fn list_triggers(&self, bot_id: Option<&str>) -> Vec<BotTrigger> {
        let inner = self.inner.lock_or_recover();
        let filter = bot_id.map(str::trim).filter(|s| !s.is_empty());
        let mut out: Vec<BotTrigger> = inner.triggers.iter()
            .filter(|t| filter.is_none_or(|bid| t.bot_id == bid)).cloned().collect();
        out.sort_by_key(|t| t.created_at);
        out
    }

    pub fn create_trigger(&self, input: BotTriggerCreateInput) -> Result<BotTrigger, String> {
        let title = input.title.trim().to_string();
        if title.is_empty() { return Err("trigger title cannot be empty".into()); }
        let now = now_ms();
        let trigger = {
            let mut inner = self.inner.lock_or_recover();
            if !inner.bots.iter().any(|b| b.id == input.bot_id) {
                return Err(format!("bot not found: {}", input.bot_id));
            }
            let record = BotTrigger {
                id: mt_host::mint_id("trig"), bot_id: input.bot_id, title, kind: input.kind,
                enabled: input.enabled.unwrap_or(true),
                project_path: clean_opt(input.project_path),
                glob_or_pattern: clean_opt(input.glob_or_pattern),
                prompt_template: input.prompt_template.trim().into(),
                action: input.action.unwrap_or_default(),
                cooldown_secs: input.cooldown_secs.unwrap_or(900),
                last_checked_at: None, last_fired_at: None, last_fingerprint: None, last_error: None,
                created_at: now, updated_at: now, extra: serde_json::Map::new(),
            };
            inner.triggers.push(record.clone());
            self.persist_triggers_locked(&inner)?;
            record
        };
        self.emit_changed("trigger_created");
        Ok(trigger)
    }

    pub fn update_trigger(&self, input: BotTriggerUpdateInput) -> Result<BotTrigger, String> {
        let now = now_ms();
        let updated = {
            let mut inner = self.inner.lock_or_recover();
            let trig = inner.triggers.iter_mut().find(|t| t.id == input.id)
                .ok_or_else(|| format!("trigger not found: {}", input.id))?;
            if let Some(title) = input.title {
                let t = title.trim().to_string();
                if t.is_empty() { return Err("trigger title cannot be empty".into()); }
                trig.title = t;
            }
            if let Some(kind) = input.kind.filter(|&k| k != trig.kind) {
                trig.kind = kind; trig.last_fingerprint = None; trig.last_error = None;
            }
            if let Some(v) = input.enabled { trig.enabled = v; }
            if let Some(p) = input.project_path {
                let c = clean_opt(p);
                if c != trig.project_path { trig.project_path = c; trig.last_fingerprint = None; }
            }
            if let Some(g) = input.glob_or_pattern {
                let c = clean_opt(g);
                if c != trig.glob_or_pattern { trig.glob_or_pattern = c; trig.last_fingerprint = None; }
            }
            if let Some(p) = input.prompt_template { trig.prompt_template = p.trim().into(); }
            if let Some(a) = input.action { trig.action = a; }
            if let Some(c) = input.cooldown_secs { trig.cooldown_secs = c; }
            trig.updated_at = now;
            let cloned = trig.clone();
            self.persist_triggers_locked(&inner)?;
            cloned
        };
        self.emit_changed("trigger_updated");
        Ok(updated)
    }

    pub fn delete_trigger(&self, id: &str) -> Result<(), String> {
        {
            let mut inner = self.inner.lock_or_recover();
            let before = inner.triggers.len();
            inner.triggers.retain(|t| t.id != id);
            if inner.triggers.len() == before { return Err(format!("trigger not found: {id}")); }
            inner.in_flight.remove(&triggers::trigger_automation_id(id));
            self.persist_triggers_locked(&inner)?;
        }
        self.emit_changed("trigger_deleted");
        Ok(())
    }

    pub(crate) fn apply_trigger_outcome(
        self: &Arc<Self>, trigger_id: &str, outcome: triggers::EvalProbeOutcome,
        run_trigger: BotAutomationTrigger, now: u64,
    ) -> Result<BotTriggerEvaluateResult, String> {
        let bot_cmd = self.bot_cmd();
        let (transition, pending_dispatch, pending_suggestion, run_id) = {
            let mut inner = self.inner.lock_or_recover();
            let idx = inner.triggers.iter().position(|t| t.id == trigger_id)
                .ok_or_else(|| format!("trigger not found: {trigger_id}"))?;
            let bot_id = inner.triggers[idx].bot_id.clone();
            let bots_snapshot = inner.bots.clone();
            let bot = bots_snapshot.iter().find(|b| b.id == bot_id).cloned()
                .ok_or_else(|| format!("bot not found: {bot_id}"))?;
            let mut transition = triggers::decide_trigger_transition(&inner.triggers[idx], outcome, now);
            let (mut dispatch, mut suggestion_req, mut run_id) = (None, None, None);

            if let Some(ref m) = transition.fire_match {
                let prompt = triggers::build_trigger_prompt(&transition.updated_trigger, m);
                match transition.updated_trigger.action {
                    BotTriggerAction::RunAutomation => {
                        if let Some((rid, pd)) = scheduler::enqueue_trigger_run_locked(&mut inner, scheduler::TriggerRunDispatch {
                            bot: &bot, bots_snapshot: &bots_snapshot, bot_cmd: &bot_cmd,
                            trigger: &transition.updated_trigger, prompt, run_trigger, now,
                        }) {
                            run_id = Some(rid);
                            dispatch = Some(pd);
                        } else {
                            transition.updated_trigger.last_fired_at = inner.triggers[idx].last_fired_at;
                            transition.updated_trigger.last_fingerprint = inner.triggers[idx].last_fingerprint.clone();
                            transition.fired = false;
                            transition.summary = "Matched, but trigger run is already in progress".into();
                        }
                    }
                    BotTriggerAction::CreateSuggestion => {
                        suggestion_req = Some((bot.id.clone(), look_around::RecordSuggestionInput {
                            bot_id: bot.id.clone(),
                            title: format!("{}: {}", transition.updated_trigger.title, m.summary),
                            rationale: prompt, project_path: m.project_path.clone(),
                            priority: BotItemPriority::Normal, fingerprint: Some(m.fingerprint.clone()),
                            extra: serde_json::Map::new(),
                        }));
                    }
                }
            }
            inner.triggers[idx] = transition.updated_trigger.clone();
            self.persist_triggers_locked(&inner)?;
            if dispatch.is_some() { self.persist_automations_locked(&inner)?; }
            (transition, dispatch, suggestion_req, run_id)
        };
        if let Some(pd) = pending_dispatch { scheduler::spawn_execution(Arc::clone(self), pd); }
        let suggestion_id = pending_suggestion.and_then(|(bid, inp)| match self.record_suggestion(&bid, inp) {
            Ok(look_around::RecordSuggestionResult::Added(s)) => Some(s.id),
            Ok(look_around::RecordSuggestionResult::Deduplicated(id)) => Some(id),
            Err(err) => { log("bots", "failed to record trigger suggestion", Some(&err)); None }
        });
        self.emit_changed(if transition.fired { "trigger_fired" } else { "trigger_checked" });
        Ok(triggers::build_evaluate_result(transition, run_id, suggestion_id))
    }

    pub fn evaluate_trigger_now(self: &Arc<Self>, id: &str) -> Result<BotTriggerEvaluateResult, String> {
        if !self.is_enabled() { return Err("bots plugin is disabled".into()); }
        let (trigger, bot) = {
            let inner = self.inner.lock_or_recover();
            let trigger = inner.triggers.iter().find(|t| t.id == id).cloned()
                .ok_or_else(|| format!("trigger not found: {id}"))?;
            let bot = inner.bots.iter().find(|b| b.id == trigger.bot_id).cloned()
                .ok_or_else(|| format!("bot not found: {}", trigger.bot_id))?;
            (trigger, bot)
        };
        let outcome = triggers::evaluate_trigger_probe(&trigger, &bot);
        self.apply_trigger_outcome(id, outcome, BotAutomationTrigger::Manual, now_ms())
    }

    pub fn evaluate_due_triggers(self: &Arc<Self>, now: u64) {
        if self.is_shutting_down() { return; }
        let due: Vec<(BotTrigger, BotRecord)> = {
            let inner = self.inner.lock_or_recover();
            let interval_ms = triggers::TRIGGER_SWEEP_INTERVAL_SECS * 1000;
            inner.triggers.iter()
                .filter(|t| t.enabled
                    && t.last_checked_at.is_none_or(|ts| now.saturating_sub(ts) >= interval_ms)
                    && !inner.in_flight.contains(&triggers::trigger_automation_id(&t.id)))
                .filter_map(|t| {
                    let bot = inner.bots.iter().find(|b| b.id == t.bot_id && b.status != BotStatus::Paused)?;
                    Some((t.clone(), bot.clone()))
                }).collect()
        };
        for (trigger, bot) in due {
            if self.is_shutting_down() { break; }
            let outcome = triggers::evaluate_trigger_probe(&trigger, &bot);
            if let Err(err) = self.apply_trigger_outcome(&trigger.id, outcome, BotAutomationTrigger::Schedule, now_ms()) {
                log("bots", "failed to apply scheduled trigger outcome", Some(&err));
            }
        }
    }
}
