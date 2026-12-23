//! `mt_host` hook implementations letting the host call into `BotsService`.

use mt_host::host_spi::{
    BotWorkerSessionSync, ChatAgentKind, ChatSessionHook, HttpExtension, OrchItemHook,
    SessionMcpConfig, SingleTurnEvent, SingleTurnPhase, SingleTurnRequest, SingleTurnSink,
};

use crate::*;

fn chat_to_bot_agent(agent: ChatAgentKind) -> BotAgent {
    match agent { ChatAgentKind::Pi => BotAgent::Pi, ChatAgentKind::Claude => BotAgent::Claude, ChatAgentKind::Codex => BotAgent::Codex }
}

fn bot_to_chat_agent(agent: BotAgent) -> ChatAgentKind {
    match agent { BotAgent::Pi => ChatAgentKind::Pi, BotAgent::Claude => ChatAgentKind::Claude, BotAgent::Codex => ChatAgentKind::Codex }
}

fn enabled_svc(weak: &Weak<BotsService>) -> Option<Arc<BotsService>> {
    weak.upgrade().filter(|s| s.is_enabled())
}

pub(crate) struct BotsChatSessionHook { pub(crate) svc: Weak<BotsService> }

impl ChatSessionHook for BotsChatSessionHook {
    fn preamble_for_session(&self, owner_id: &str, extra_automation_rules: bool) -> Option<String> {
        enabled_svc(&self.svc)?.preamble_for_bot(owner_id, extra_automation_rules)
    }

    fn preamble_for_tab(&self, owner_id: &str, tab_id: &str, extra_automation_rules: bool) -> Option<String> {
        enabled_svc(&self.svc)?.preamble_for_bot_tab(owner_id, tab_id, extra_automation_rules)
    }

    fn env_for_session(&self, owner_id: &str, tab_id: &str) -> Vec<(String, String)> {
        enabled_svc(&self.svc).map(|s| s.env_for_bot_session(owner_id, tab_id)).unwrap_or_default()
    }

    fn cleared_env_keys(&self) -> Vec<String> {
        if self.svc.upgrade().is_some_and(|s| !s.is_enabled()) { return Vec::new(); }
        vec![mcp_tools::PI_BOT_TOOLS_ENV.into(), "MT_BOT_SESSION_ROLE".into()]
    }

    fn resolve_mcp(&self, owner_id: &str, agent: ChatAgentKind) -> Option<SessionMcpConfig> {
        let svc = enabled_svc(&self.svc)?;
        let bot = svc.get_bot(owner_id)?;
        let (bot_home, data_dir) = (PathBuf::from(bot.home_path), svc.data_dir().to_path_buf());
        let (servers, warnings) = mcp_tools::resolve_enabled_servers(&data_dir, owner_id, &bot_home);
        for w in warnings { log("bots", "bot MCP tool warning", Some(&format!("{owner_id}: {w}"))); }
        if servers.is_empty() { return Some(SessionMcpConfig::default()); }
        match agent {
            ChatAgentKind::Claude => match mcp_tools::write_claude_runtime_mcp_file(&data_dir, owner_id, &servers) {
                Ok(path) => Some(SessionMcpConfig { claude_mcp_config_path: path, ..Default::default() }),
                Err(err) => { log("bots", "failed to write temporary Claude MCP config", Some(&format!("{owner_id}: {err}"))); Some(SessionMcpConfig::default()) }
            },
            ChatAgentKind::Codex => {
                let inj = mcp_tools::build_codex_mcp_overrides(&servers);
                for c in &inj.conflicts { log("bots", "skipped conflicting Codex MCP server", Some(&format!("{owner_id}: {}", c.reason))); }
                Some(SessionMcpConfig { codex_mcp_config: inj.config, ..Default::default() })
            }
            ChatAgentKind::Pi => match mcp_tools::build_pi_mcp_env_payload(&servers) {
                Ok(payload) => Some(SessionMcpConfig { pi_mcp_env: payload.map(|p| (mcp_tools::PI_BOT_TOOLS_ENV.into(), p)), ..Default::default() }),
                Err(err) => { log("bots", "failed to build Pi MCP payload", Some(&format!("{owner_id}: {err}"))); Some(SessionMcpConfig::default()) }
            },
        }
    }

    fn resolve_policy_home(&self, owner_id: &str) -> Option<PathBuf> {
        enabled_svc(&self.svc)?.get_bot(owner_id).map(|b| PathBuf::from(b.home_path))
    }

    fn on_stdout_json(&self, agent: ChatAgentKind, target_id: &str, owner_id: Option<&str>, record: &serde_json::Value) -> bool {
        let Some(svc) = enabled_svc(&self.svc) else { return false };
        match usage_limit::detect_usage_limit_from_json(chat_to_bot_agent(agent), record, now_ms(), cron::local_offset_secs()) {
            Some(d) => { svc.record_usage_limit_stop(target_id, owner_id.map(str::to_string), d); true }
            None => false,
        }
    }

    fn on_output_text(&self, agent: ChatAgentKind, target_id: &str, owner_id: Option<&str>, text: &str) -> bool {
        let Some(svc) = enabled_svc(&self.svc) else { return false };
        match usage_limit::detect_usage_limit_from_text(chat_to_bot_agent(agent), text, now_ms(), cron::local_offset_secs()) {
            Some(d) => { svc.record_usage_limit_stop(target_id, owner_id.map(str::to_string), d); true }
            None => false,
        }
    }

    fn on_turn_success(&self, target_id: &str) {
        if let Some(svc) = enabled_svc(&self.svc) { svc.clear_usage_limit_stop(target_id); }
    }

    fn on_turn_end(&self, orch_session_id: &str) {
        if let Some(svc) = enabled_svc(&self.svc) { svc.on_session_turn_end(orch_session_id); }
    }
}

pub(crate) struct BotsHttpExtension { pub(crate) svc: Weak<BotsService> }

impl HttpExtension for BotsHttpExtension {
    fn dispatch_http(&self, method: &str, path: &str, query: &str, headers: &HashMap<String, String>, body: &[u8]) -> Option<(u16, String)> {
        if path != "/v1/bots" && !path.starts_with("/v1/bots/") { return None; }
        Some(match self.svc.upgrade() {
            Some(svc) if !svc.is_enabled() => (503, serde_json::json!({"error": "bots plugin is disabled"}).to_string()),
            Some(svc) => http::dispatch(&svc, method, path, query, headers, body),
            None => (503, r#"{"ok":false,"error":"bots service not initialized"}"#.into()),
        })
    }

    fn check_http_policy(&self, session_id: Option<&str>, method: &str, path: &str) -> Result<(), String> {
        let Some(svc) = self.svc.upgrade() else { return Ok(()) };
        if !svc.is_enabled() {
            return if path == "/v1/bots" || path.starts_with("/v1/bots/") { Err("bots plugin is disabled".into()) } else { Ok(()) };
        }
        svc.policy_registry.check_http_route(session_id, method, path).map_err(str::to_string)
    }
}

pub(crate) struct BotsOrchItemHook { pub(crate) svc: Weak<BotsService> }

impl OrchItemHook for BotsOrchItemHook {
    fn resolve_owner_for_session(&self, session_id: &str) -> Option<String> {
        enabled_svc(&self.svc)?.resolve_bot_id_for_session(session_id)
    }

    fn validate_item_belongs_to_owner(&self, owner_id: &str, item_id: &str) -> Result<(), (u16, String)> {
        enabled_svc(&self.svc).map_or(Ok(()), |s| s.validate_item_belongs_to_bot(owner_id, item_id))
    }

    fn link_worker_to_item(&self, owner_id: &str, item_id: &str, worker_id: &str, title: Option<&str>) -> Result<(), String> {
        enabled_svc(&self.svc).map_or(Ok(()), |s| s.link_worker_to_item(owner_id, item_id, worker_id, title).map(|_| ()).map_err(|(_, m)| m))
    }

    fn sync_worker_session(&self, owner_id: &str, sync: &BotWorkerSessionSync) {
        if let Some(svc) = enabled_svc(&self.svc) { svc.sync_worker_session(owner_id, sync); }
    }
}

struct BotsRunSink {
    transcript: Mutex<Option<transcript::TranscriptWriter>>,
    req: AutomationExecRequest,
}

impl SingleTurnSink for BotsRunSink {
    fn on_event(&self, event: SingleTurnEvent) {
        let ts = now_ms();
        let line = match event {
            SingleTurnEvent::Progress { phase, status_line, text_preview } => {
                let mapped = match phase {
                    SingleTurnPhase::Starting => BotAutomationProgressPhase::Starting,
                    SingleTurnPhase::Streaming => BotAutomationProgressPhase::Streaming,
                    SingleTurnPhase::Retrying => BotAutomationProgressPhase::Retrying,
                    SingleTurnPhase::Finished => BotAutomationProgressPhase::Finished,
                    SingleTurnPhase::Failed => BotAutomationProgressPhase::Failed,
                };
                self.req.emit_progress(mapped, status_line, text_preview, None);
                return;
            }
            SingleTurnEvent::AssistantText { text } => transcript::BotRunTranscriptLine::Assistant { ts, text },
            SingleTurnEvent::ToolCall { tool, input } => transcript::BotRunTranscriptLine::ToolCall { ts, tool, input },
            SingleTurnEvent::PolicyDenied { tool, reason } => transcript::BotRunTranscriptLine::PolicyDenied { ts, tool, reason },
            SingleTurnEvent::Usage { input_tokens, output_tokens, cache_tokens, cost_usd } =>
                transcript::BotRunTranscriptLine::Usage { ts, input_tokens, output_tokens, cache_tokens, cost_usd },
            SingleTurnEvent::Error { message } => transcript::BotRunTranscriptLine::Error { ts, message },
        };
        if let Some(w) = self.transcript.lock_or_recover().as_mut() { let _ = w.append(&line); }
    }
}

pub(crate) struct BotsAutomationRunner;

impl AutomationRunner for BotsAutomationRunner {
    fn execute(&self, req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        let bot_home = PathBuf::from(&req.bot.home_path);
        let mut writer = match transcript::TranscriptWriter::open(&bot_home, &req.run_id) {
            Ok(mut w) => { let _ = w.append(&transcript::BotRunTranscriptLine::Prompt { ts: now_ms(), text: req.prompt.clone() }); Some(w) }
            Err(err) => { log("bots", "failed to open run transcript writer (continuing without transcript)", Some(&format!("{}/{}: {err}", req.bot.id, req.run_id))); None }
        };
        let single_req = SingleTurnRequest {
            agent: bot_to_chat_agent(req.bot.agent), owner_id: req.bot.id.clone(),
            home_path: bot_home.clone(), run_id: req.run_id.clone(),
            run_session_id: req.run_session_id.clone(), execution_policy: req.execution_policy,
            prompt: req.prompt.clone(), model: req.bot.model.clone(), provider: req.bot.provider.clone(),
            effort: normalize_bot_effort(req.bot.agent, req.bot.effort.as_deref()),
            permission: normalize_bot_permission(&req.bot.permission),
        };
        let sink = BotsRunSink { transcript: Mutex::new(writer.take()), req: req.clone() };
        let result = mt_host::host_spi::run_single_turn(single_req, &sink)?;
        drop(sink);
        Ok(AutomationExecResult {
            reply_text: result.reply_text, session_id: result.session_id,
            activity: result.activity, has_transcript: transcript::has_transcript(&bot_home, &req.run_id),
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    struct NoopAutomationRunner;
    impl AutomationRunner for NoopAutomationRunner {
        fn execute(
            &self,
            _req: AutomationExecRequest,
        ) -> Result<AutomationExecResult, String> {
            Ok(AutomationExecResult {
                reply_text: "NO_REPLY".into(),
                session_id: None,
                activity: Vec::new(),
                has_transcript: false,
            })
        }
    }

    struct RecordingSingleTurn {
        requests: StdMutex<Vec<mt_host::host_spi::SingleTurnRequest>>,
    }

    impl mt_host::host_spi::SingleTurnRunner for RecordingSingleTurn {
        fn run_single_turn(
            &self,
            req: mt_host::host_spi::SingleTurnRequest,
            _sink: &dyn mt_host::host_spi::SingleTurnSink,
        ) -> Result<mt_host::host_spi::SingleTurnResult, String> {
            self.requests.lock().unwrap().push(req);
            Ok(mt_host::host_spi::SingleTurnResult {
                reply_text: "ok".into(),
                session_id: None,
                activity: Vec::new(),
            })
        }
    }

    #[test]
    fn single_turn_normalizes_legacy_permission_and_agent_effort() {
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-hooks-normalize-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let svc = BotsService::new_for_test(
            dir.clone(),
            Arc::new(NoopAutomationRunner),
        );
        let base = svc
            .create_bot(BotCreateInput {
                name: "Legacy".to_string(),
                ..Default::default()
            })
            .unwrap();

        let recorder = Arc::new(RecordingSingleTurn {
            requests: StdMutex::new(Vec::new()),
        });
        mt_host::host_spi::register_single_turn_runner(recorder.clone());

        let cases = [
            (BotAgent::Claude, "full", Some("max"), "bypassPermissions", Some("max")),
            (BotAgent::Claude, "default", Some("xhigh"), "acceptEdits", Some("xhigh")),
            (BotAgent::Claude, "bogus", Some("bogus"), "acceptEdits", None),
            (BotAgent::Codex, "full", Some("max"), "bypassPermissions", None),
            (BotAgent::Pi, "default", Some("max"), "acceptEdits", Some("max")),
        ];
        for (idx, (agent, permission, effort, expected_permission, expected_effort)) in
            cases.into_iter().enumerate()
        {
            let mut bot = base.clone();
            bot.agent = agent;
            bot.permission = permission.to_string();
            bot.effort = effort.map(ToString::to_string);
            let req = AutomationExecRequest {
                bot,
                automation: BotAutomation {
                    id: format!("auto_{idx}"),
                    bot_id: base.id.clone(),
                    title: "Test".into(),
                    prompt: "say hi".into(),
                    kind: BotAutomationKind::Standard,
                    enabled: true,
                    schedule_kind: BotScheduleKind::Interval,
                    schedule_expr: "60".into(),
                    last_run_at: None,
                    next_run_at: None,
                    last_status: None,
                    last_summary: None,
                    created_at: 0,
                    updated_at: 0,
                    extra: serde_json::Map::new(),
                },
                run_id: format!("run_{idx}"),
                run_session_id: format!("botrun_run_{idx}"),
                execution_policy: mt_host::execution_policy::SessionExecutionPolicy::Full,
                prompt: "say hi".into(),
                attempt: 1,
                max_attempts: 1,
                progress: None,
            };
            BotsAutomationRunner.execute(req).unwrap();
            let requests = recorder.requests.lock().unwrap();
            let last = requests.last().unwrap();
            assert_eq!(last.permission, expected_permission, "case {idx}");
            assert_eq!(last.effort.as_deref(), expected_effort, "case {idx}");
        }

        drop(svc);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
