//! Automation definitions and manual runs.

use crate::*;

impl BotsService {
    pub fn create_automation(&self, input: BotAutomationCreateInput) -> Result<BotAutomation, String> {
        let title = input.title.trim().to_string();
        if title.is_empty() { return Err("automation title cannot be empty".into()); }
        let prompt = input.prompt.trim().to_string();
        if prompt.is_empty() { return Err("automation prompt cannot be empty".into()); }
        let expr = input.schedule_expr.trim().to_string();
        let now = now_ms();
        let computed_next = compute_next_run(&input.schedule_kind, &expr, now)?;
        let enabled = input.enabled.unwrap_or(true);
        let automation = {
            let mut inner = self.inner.lock_or_recover();
            if !inner.bots.iter().any(|b| b.id == input.bot_id) {
                return Err(format!("bot not found: {}", input.bot_id));
            }
            let auto = BotAutomation {
                id: mt_host::mint_id("auto"), bot_id: input.bot_id, title, prompt,
                kind: input.kind.unwrap_or_default(), enabled, schedule_kind: input.schedule_kind,
                schedule_expr: expr, last_run_at: None,
                next_run_at: if enabled { computed_next } else { None },
                last_status: None, last_summary: None, created_at: now, updated_at: now,
                extra: serde_json::Map::new(),
            };
            inner.automations.push(auto.clone());
            self.persist_automations_locked(&inner)?;
            auto
        };
        self.emit_changed("automation_created");
        Ok(automation)
    }

    pub fn update_automation(&self, input: BotAutomationUpdateInput) -> Result<BotAutomation, String> {
        let now = now_ms();
        let updated = {
            let mut inner = self.inner.lock_or_recover();
            let auto = inner.automations.iter_mut().find(|a| a.id == input.id)
                .ok_or_else(|| format!("automation not found: {}", input.id))?;
            if let Some(title) = input.title {
                let t = title.trim();
                if t.is_empty() { return Err("automation title cannot be empty".into()); }
                auto.title = t.into();
            }
            if let Some(prompt) = input.prompt {
                let p = prompt.trim();
                if p.is_empty() { return Err("automation prompt cannot be empty".into()); }
                auto.prompt = p.into();
            }
            let mut schedule_changed = false;
            if let Some(kind) = input.schedule_kind.filter(|&k| k != auto.schedule_kind) {
                auto.schedule_kind = kind; schedule_changed = true;
            }
            if let Some(expr) = input.schedule_expr.map(|s| s.trim().to_string()).filter(|e| *e != auto.schedule_expr) {
                auto.schedule_expr = expr; schedule_changed = true;
            }
            if let Some(enabled) = input.enabled.filter(|&e| e != auto.enabled) {
                auto.enabled = enabled; schedule_changed = true;
            }
            if schedule_changed || (auto.enabled && auto.next_run_at.is_none()) {
                let next = compute_next_run(&auto.schedule_kind, &auto.schedule_expr, now)?;
                auto.next_run_at = if auto.enabled { next } else { None };
            }
            auto.updated_at = now;
            let cloned = auto.clone();
            self.persist_automations_locked(&inner)?;
            cloned
        };
        self.emit_changed("automation_updated");
        Ok(updated)
    }

    pub fn delete_automation(&self, automation_id: &str) -> Result<(), String> {
        {
            let mut inner = self.inner.lock_or_recover();
            let before = inner.automations.len();
            inner.automations.retain(|a| a.id != automation_id);
            if inner.automations.len() == before {
                return Err(format!("automation not found: {automation_id}"));
            }
            inner.runs.retain(|r| r.automation_id != automation_id);
            inner.in_flight.remove(automation_id);
            self.persist_automations_locked(&inner)?;
        }
        self.emit_changed("automation_deleted");
        Ok(())
    }

    pub fn run_automation_now(self: &Arc<Self>, automation_id: &str) -> Result<BotAutomationRun, String> {
        if !self.is_enabled() { return Err("bots plugin is disabled".into()); }
        let (run, dispatch) = scheduler::prepare_manual_run(self, automation_id, now_ms())?;
        scheduler::spawn_execution(Arc::clone(self), dispatch);
        Ok(run)
    }
}
