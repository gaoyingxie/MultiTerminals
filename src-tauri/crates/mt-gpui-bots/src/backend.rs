//! Standalone automation runner for Bots UI fixtures and tests.
//!
//! [`crate::view::BotsView`] and [`crate::actions::execute_action`] call
//! `Arc<BotsService>` directly on `spawn_blocking` workers without a trait or
//! global-wrapper hop.

use std::ops::Deref;
use std::sync::Arc;

use mt_plugin_bots::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
use mt_plugin_bots::types::{BotProfileFiles, BotSnapshot, BotTrigger};
use mt_plugin_bots::BotsService;

/// Runner used when constructing a standalone `BotsService` for the UI without
/// the host automation runner. `run_automation_now` will report an error rather
/// than fake a run result.
pub struct SilentAutomationRunner;

impl AutomationRunner for SilentAutomationRunner {
    fn execute(&self, _req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        Err("automation runner is not attached to this Bots view".to_string())
    }
}

// Minimal compatibility shim for `headless.rs` (owned by parallel Wave A4);
// production code and views hold `Arc<BotsService>` directly.
#[doc(hidden)]
pub trait BotsBackend: Send + Sync + 'static {
    fn snapshot(&self) -> Result<BotSnapshot, String>;
}

#[doc(hidden)]
pub struct ServiceBackend {
    service: Arc<BotsService>,
}

impl ServiceBackend {
    pub fn new(service: Arc<BotsService>) -> Self {
        Self { service }
    }

    pub fn service(&self) -> &Arc<BotsService> {
        &self.service
    }

    pub fn profile_read(&self, bot_id: &str) -> Result<BotProfileFiles, String> {
        self.service.read_profile(bot_id)
    }

    pub fn triggers_list(&self, bot_id: Option<&str>) -> Result<Vec<BotTrigger>, String> {
        Ok(self.service.list_triggers(bot_id))
    }
}

impl Deref for ServiceBackend {
    type Target = Arc<BotsService>;

    fn deref(&self) -> &Self::Target {
        &self.service
    }
}

impl BotsBackend for ServiceBackend {
    fn snapshot(&self) -> Result<BotSnapshot, String> {
        Ok(self.service.snapshot())
    }
}
