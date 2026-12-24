//! Single source of truth for agent session rules shared across GPUI chat, bots, side chats, and workflow steps.

use serde_json::json;

use mt_core::chat_process::{normalize_launch_spec, ChatProcessSpec, LaunchSpecInput, LaunchSurface, ValidatedLaunchSpec};
use mt_gpui_chat::model::protocol::{
    claude_get_settings_request, codex_request_line, pi_get_available_models_line,
    pi_get_available_thinking_levels_line, pi_get_commands_line, pi_get_state_line,
};
use mt_gpui_chat::model::types::ChatPermission;

use super::engine::{ChatSessionState, Effect};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentKind { Pi, Claude, Codex }

impl AgentKind {
    pub const ALL: [AgentKind; 3] = [Self::Pi, Self::Claude, Self::Codex];
    pub fn command(self) -> &'static str { match self { Self::Pi => "pi", Self::Claude => "claude", Self::Codex => "codex" } }
    pub fn label(self) -> &'static str { match self { Self::Pi => "Pi", Self::Claude => "Claude", Self::Codex => "Codex" } }
    pub fn icon(self) -> gpui::SharedString { match self { Self::Pi => "icons/agent-pi.svg", Self::Claude => "icons/agent-claude.svg", Self::Codex => "icons/agent-codex.svg" }.into() }
    pub fn icon_color(self, theme: &mt_gpui_theme::GraphiteTheme) -> mt_gpui_theme::Color { match self { Self::Claude => theme.brand_claude, Self::Pi => theme.brand_pi, Self::Codex => theme.brand_codex } }
    pub fn title_mentions(self, title: &str) -> bool {
        title.split(|c: char| !c.is_ascii_alphanumeric()).any(|word| word.eq_ignore_ascii_case(self.label()))
    }
    pub fn from_command(command: &str) -> Option<Self> {
        match command.trim().to_ascii_lowercase().as_str() {
            "pi" => Some(Self::Pi), "claude" => Some(Self::Claude), "codex" => Some(Self::Codex), _ => None,
        }
    }
    pub fn default_permission(self) -> Option<&'static str> {
        (self != Self::Pi).then_some(mt_core::chat_process::DEFAULT_PERMISSION)
    }
    pub fn supports_live_mcp(self) -> bool { matches!(self, Self::Claude) }
    pub fn login_hint(self, _pi_auth: Option<&mt_core::pi_auth::PiAuth>) -> Option<String> { None }
    pub const fn to_wire(self) -> mt_core::agent_kind::AgentKind {
        match self {
            Self::Pi => mt_core::agent_kind::AgentKind::Pi,
            Self::Claude => mt_core::agent_kind::AgentKind::Claude,
            Self::Codex => mt_core::agent_kind::AgentKind::Codex,
        }
    }
}

pub fn new_session_id() -> String { mt_core::state::mint_uuid_v4() }
pub fn parse_permission(value: &str) -> ChatPermission { mt_gpui_chat::model::types::permission_of(Some(value)) }
pub fn permission_flag(agent: AgentKind, permission: &ChatPermission) -> Option<String> {
    (agent != AgentKind::Pi).then(|| permission.as_str().into())
}

pub fn resumable_conversation(agent: AgentKind, cwd: &str, stored: &str) -> bool {
    let stored = stored.trim();
    if stored.is_empty() { return false; }
    match agent {
        AgentKind::Pi => mt_core::pi_session::is_session_id(stored),
        AgentKind::Claude | AgentKind::Codex => mt_core::agent_session::resume_command(&mt_core::paths::home_dir(), cwd, agent.command(), stored).is_some(),
    }
}

pub fn resume_sessions_for(agent: AgentKind, cwd: &str, home: &str) -> Vec<mt_core::chat::ChatSessionSummary> {
    match agent {
        AgentKind::Pi => mt_core::pi_session::sessions(cwd),
        AgentKind::Claude => mt_core::agent_session::claude_sessions(home, cwd),
        AgentKind::Codex => mt_core::codex_session::codex_sessions(&mt_core::codex_session::codex_home(home), cwd),
    }
}

fn normalize_known_agent_spec(input: LaunchSpecInput) -> ChatProcessSpec {
    match normalize_launch_spec(input) {
        Ok(spec) => spec,
        Err(_) => unreachable!("AgentKind always maps to a canonical agent name"),
    }
}

pub fn state_launch_input(
    state: &ChatSessionState, tab_id: &str, session_id: Option<String>,
    session_file: Option<String>, fork_from: Option<String>, fresh: Option<bool>,
) -> LaunchSpecInput {
    LaunchSpecInput {
        tab_id: tab_id.into(), cwd: state.cwd.clone(), agent: Some(state.agent.command().into()),
        surface: LaunchSurface::Interactive, permission: permission_flag(state.agent, &state.permission),
        restricted: false, session_file, session_id, fork_from, fresh,
        provider: state.provider.clone(), model: state.model.clone(), split_pi_model_prefix: false,
        effort: state.effort.clone(), thinking_level: state.thinking_level.clone(),
        extra_args: state.extra_args.clone(), bot_id: state.bot_id.clone(),
    }
}

pub fn build_validated_state_spec(
    state: &ChatSessionState, tab_id: &str, session_id: Option<String>,
    session_file: Option<String>, fork_from: Option<String>, fresh: Option<bool>,
) -> Result<ValidatedLaunchSpec, String> {
    ValidatedLaunchSpec::build(state_launch_input(state, tab_id, session_id, session_file, fork_from, fresh))
}

pub fn fresh_spec(tab_id: &str, agent: AgentKind, cwd: &str, session_id: &str) -> ChatProcessSpec {
    normalize_known_agent_spec(LaunchSpecInput {
        tab_id: tab_id.into(), cwd: cwd.into(), agent: Some(agent.command().into()),
        surface: LaunchSurface::Interactive, permission: agent.default_permission().map(str::to_string),
        restricted: false, session_file: None, session_id: Some(session_id.into()),
        fork_from: None, fresh: Some(true), provider: None, model: None,
        split_pi_model_prefix: false, effort: None, thinking_level: None, extra_args: Vec::new(), bot_id: None,
    })
}

pub fn fresh_spec_from_state(state: &ChatSessionState, tab_id: &str, session_id: &str) -> ChatProcessSpec {
    normalize_known_agent_spec(state_launch_input(state, tab_id, Some(session_id.into()), None, None, Some(true)))
}

pub fn side_tab_id(base_tab_id: &str, ordinal: usize) -> String {
    let suffix = format!("-side-{}", ordinal.max(1));
    let head: String = base_tab_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' }).collect();
    let head = if head.is_empty() { "tab" } else { head.as_str() };
    let room = 128usize.saturating_sub(suffix.len()).max(1);
    format!("{}{suffix}", head.chars().take(room).collect::<String>())
}

pub fn side_spec(base: &ChatProcessSpec, ordinal: usize, new_session_id: &str) -> ChatProcessSpec {
    let agent = base.agent.as_deref().and_then(AgentKind::from_command).unwrap_or(AgentKind::Pi);
    normalize_known_agent_spec(LaunchSpecInput {
        tab_id: side_tab_id(&base.tab_id, ordinal), cwd: base.cwd.clone(), agent: Some(agent.command().into()),
        surface: LaunchSurface::Interactive,
        permission: base.permission.clone().or_else(|| agent.default_permission().map(str::to_string)),
        restricted: false, session_file: None,
        session_id: matches!(agent, AgentKind::Pi | AgentKind::Claude).then(|| new_session_id.into()),
        fork_from: None, fresh: Some(true), provider: base.provider.clone(), model: base.model.clone(),
        split_pi_model_prefix: false, effort: None, thinking_level: None, extra_args: base.extra_args.clone(), bot_id: None,
    })
}

pub(super) fn clean_model(raw: Option<&str>) -> Option<String> { mt_core::agent_policy::clean_model(raw) }
pub(super) fn clean_provider(agent: AgentKind, model: Option<&str>, provider: Option<&str>) -> Option<String> {
    mt_core::agent_policy::clean_provider(agent.command(), model, provider)
}

pub fn normalize_session_model_provider(state: &mut ChatSessionState) {
    let (model, provider) = mt_core::agent_policy::clean_model_and_provider(state.agent.command(), state.model.as_deref(), state.provider.as_deref(), false);
    state.model = model;
    state.provider = provider;
}

pub fn apply_state_to_launch_spec(state: &ChatSessionState, spec: &mut ChatProcessSpec) {
    let mut input = state_launch_input(state, &spec.tab_id, spec.session_id.clone(), spec.session_file.clone(), spec.fork_from.clone(), spec.fresh);
    input.cwd = spec.cwd.clone();
    input.bot_id = spec.bot_id.clone().or_else(|| state.bot_id.clone());
    *spec = normalize_known_agent_spec(input);
}

pub fn clear_persisted_pi_model(state: &mut ChatSessionState) {
    if state.agent == AgentKind::Pi { state.provider = None; state.model = None; }
}

impl ChatSessionState {
    pub fn pi_handshake_requests(&mut self) -> Vec<Effect> {
        if self.agent != AgentKind::Pi || !self.is_live() { return Vec::new(); }
        let (id1, id2, id3, id4) = (self.next_pi_id(), self.next_pi_id(), self.next_pi_id(), self.next_pi_id());
        vec![
            Effect::SendLine(pi_get_state_line(&id1)),
            Effect::SendLine(pi_get_available_thinking_levels_line(&id2)),
            Effect::SendLine(pi_get_commands_line(&id3)),
            Effect::SendLine(pi_get_available_models_line(&id4)),
        ]
    }

    pub fn codex_handshake_requests(&mut self) -> Vec<Effect> {
        if self.agent != AgentKind::Codex || !self.is_live() { return Vec::new(); }
        let (m_id, s_id, mcp_id) = (self.next_codex_request("model/list"), self.next_codex_request("skills/list"), self.next_codex_request("mcpServerStatus/list"));
        vec![
            Effect::SendLine(codex_request_line(m_id, "model/list", json!({"limit": 100}))),
            Effect::SendLine(codex_request_line(s_id, "skills/list", json!({"cwds": [self.cwd]}))),
            Effect::SendLine(codex_request_line(mcp_id, "mcpServerStatus/list", json!({"limit": 100}))),
        ]
    }

    pub fn startup_handshake_requests(&mut self, info: &mt_core::chat_process::ChatProcessInfo) -> Vec<Effect> {
        if !self.is_live() { return Vec::new(); }
        if info.reused && (self.busy || self.compacting) {
            if matches!(self.agent, AgentKind::Claude | AgentKind::Pi) {
                self.handshake_deferred = true;
                return Vec::new();
            }
        }
        match self.agent {
            AgentKind::Claude => {
                let cid = self.next_id("control");
                let (line, purpose) = claude_get_settings_request(&cid);
                self.controls.track_with_id(cid, purpose, Self::now_ms_u64());
                vec![Effect::SendLine(line)]
            }
            AgentKind::Pi => self.pi_handshake_requests(),
            AgentKind::Codex => {
                self.codex_developer_instructions = info.developer_instructions.clone();
                if info.reused {
                    if let Some(thread) = info.thread_id.clone().filter(|id| !id.trim().is_empty()) {
                        self.codex_thread_id = Some(thread.clone());
                        if self.conversation_id.is_none() { self.conversation_id = Some(thread); }
                    }
                    return self.codex_handshake_requests();
                }
                let init_id = self.next_codex_request("initialize");
                vec![Effect::SendLine(codex_request_line(init_id, "initialize", json!({
                    "clientInfo": { "name": "multi-terminals", "title": "MultiTerminals", "version": env!("CARGO_PKG_VERSION") },
                    "capabilities": {"experimentalApi": true},
                })))]
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_session_id_is_a_claude_safe_uuid() {
        let id = new_session_id();
        assert!(mt_core::agent_session::is_agent_session_id(&id));
        assert_ne!(id, new_session_id());
    }

    #[test]
    fn permission_flag_matches_old_agent_defaults() {
        assert_eq!(permission_flag(AgentKind::Pi, &ChatPermission::AcceptEdits), None);
        assert_eq!(
            permission_flag(AgentKind::Claude, &ChatPermission::BypassPermissions),
            Some("bypassPermissions".to_string())
        );
        assert_eq!(parse_permission("bogus"), ChatPermission::AcceptEdits);
    }

    #[test]
    fn bot_launch_config_propagates_to_fresh_and_restart_specs() {
        let mut state = ChatSessionState::new("bot-tab", AgentKind::Claude, "C:/work");
        state.provider = Some("anthropic".into());
        state.model = Some("claude-opus".into());
        state.effort = Some("high".into());
        state.extra_args = vec!["--effort".into(), "low".into(), "--effort=medium".into()];
        state.permission = ChatPermission::Manual;
        state.bot_id = Some("bot-1".into());
        let session_id = new_session_id();
        let mut spec = fresh_spec("bot-tab", AgentKind::Claude, "C:/work", &session_id);
        spec.bot_id = Some("bot-1".into());
        apply_state_to_launch_spec(&state, &mut spec);
        assert_eq!(spec.model.as_deref(), Some("claude-opus"));
        assert_eq!(
            spec.permission,
            permission_flag(AgentKind::Claude, &ChatPermission::Manual)
        );
        assert_eq!(spec.bot_id.as_deref(), Some("bot-1"));
        assert_eq!(spec.extra_args, vec!["--effort=high".to_string()]);
        assert!(mt_core::chat_process::validate(&spec).is_ok());
        let restarted = state.restart_spec("bot-tab", None);
        assert_eq!(restarted.model.as_deref(), Some("claude-opus"));
        assert_eq!(restarted.permission, spec.permission);
        assert_eq!(restarted.bot_id.as_deref(), Some("bot-1"));
        assert_eq!(restarted.extra_args, vec!["--effort=high".to_string()]);
        assert!(mt_core::chat_process::validate(&restarted).is_ok());
        let fresh_from_state = fresh_spec_from_state(&state, "bot-tab", &session_id);
        assert_eq!(fresh_from_state.bot_id.as_deref(), Some("bot-1"));
    }

    #[test]
    fn apply_state_normalizes_legacy_claude_effort_without_state_effort() {
        let mut state = ChatSessionState::new("legacy-tab", AgentKind::Claude, "C:/work");
        state.extra_args = vec!["--effort".into(), "max".into()];
        let session_id = new_session_id();
        let mut spec = fresh_spec("legacy-tab", AgentKind::Claude, "C:/work", &session_id);
        apply_state_to_launch_spec(&state, &mut spec);
        assert_eq!(spec.extra_args, vec!["--effort=max".to_string()]);
        assert!(mt_core::chat_process::validate(&spec).is_ok());
    }

    #[test]
    fn fresh_and_side_specs_follow_agent_rules() {
        let id = new_session_id();
        let pi = fresh_spec("t1", AgentKind::Pi, "C:/w", &id);
        assert_eq!(pi.permission, None);
        assert_eq!(pi.session_id.as_deref(), Some(id.as_str()));
        assert_eq!(pi.fresh, Some(true));

        let claude = fresh_spec("t2", AgentKind::Claude, "C:/w", &id);
        assert_eq!(claude.permission.as_deref(), Some("acceptEdits"));
        let side = side_spec(&claude, 2, &new_session_id());
        assert!(side.tab_id.ends_with("-side-2"));
        assert_eq!(side.fresh, Some(true));
        assert_eq!(side.permission.as_deref(), Some("acceptEdits"));
    }

    #[test]
    fn restored_pi_session_drops_stale_provider_and_model_cli_args() {
        let mut state = ChatSessionState::new("s_tab", AgentKind::Pi, "C:/Users/alice/projects/demo");
        state.conversation_id = Some("8599b8b9-3e2d-40be-a882-533d16d2cd79".into());
        state.provider = Some("claude".into());
        state.model = Some("deepseek-flash[1m]".into());
        clear_persisted_pi_model(&mut state);
        let spec = state.restart_spec("s_tab", None);
        assert_eq!(spec.session_id.as_deref(), Some("8599b8b9-3e2d-40be-a882-533d16d2cd79"));
        assert_eq!(spec.provider, None);
        assert_eq!(spec.model, None);
        assert_eq!(spec.fresh, Some(false));
    }

    #[test]
    fn parse_permission_maps_legacy_full_and_default_tiers() {
        assert_eq!(parse_permission("full"), ChatPermission::BypassPermissions);
        assert_eq!(parse_permission("default"), ChatPermission::AcceptEdits);
        assert_eq!(parse_permission(" default "), ChatPermission::AcceptEdits);
        assert_eq!(parse_permission("plan"), ChatPermission::Plan);
        assert_eq!(parse_permission("bogus"), ChatPermission::AcceptEdits);
    }

    #[test]
    fn apply_state_keeps_codex_effort_out_of_launch_args_and_strips_stale_flags() {
        let mut state = ChatSessionState::new("codex-tab", AgentKind::Codex, "C:/work");
        state.effort = Some("high".into());
        state.extra_args = vec![
            "--effort".into(),
            "low".into(),
            "--effort=max".into(),
            "--thinking".into(),
            "high".into(),
            "--config=model_reasoning_effort=high".into(),
        ];
        let id = new_session_id();
        let mut spec = fresh_spec("codex-tab", AgentKind::Codex, "C:/work", &id);
        apply_state_to_launch_spec(&state, &mut spec);
        assert_eq!(spec.extra_args, vec!["--config=model_reasoning_effort=high".to_string()]);
        assert!(mt_core::chat_process::validate(&spec).is_ok());
        // UI keeps the selected effort for turn/start.
        assert_eq!(state.effort.as_deref(), Some("high"));
    }

    #[test]
    fn apply_state_falls_back_to_pi_thinking_level_and_strips_invalid_flags() {
        let id = new_session_id();
        let mut thinking_only = ChatSessionState::new("pi-thinking", AgentKind::Pi, "C:/work");
        thinking_only.thinking_level = Some("max".into());
        thinking_only.extra_args = vec!["--effort=high".into(), "--thinking=low".into()];
        let mut spec = fresh_spec("pi-thinking", AgentKind::Pi, "C:/work", &id);
        apply_state_to_launch_spec(&thinking_only, &mut spec);
        assert_eq!(spec.extra_args, vec!["--thinking".to_string(), "max".to_string()]);
        assert!(mt_core::chat_process::validate(&spec).is_ok());

        let mut effort_only = ChatSessionState::new("pi-effort", AgentKind::Pi, "C:/work");
        effort_only.effort = Some("high".into());
        let mut spec = fresh_spec("pi-effort", AgentKind::Pi, "C:/work", &id);
        apply_state_to_launch_spec(&effort_only, &mut spec);
        assert_eq!(spec.extra_args, vec!["--thinking".to_string(), "high".to_string()]);

        let mut invalid = ChatSessionState::new("pi-invalid", AgentKind::Pi, "C:/work");
        invalid.effort = Some("bogus".into());
        invalid.thinking_level = Some("bogus".into());
        let mut spec = fresh_spec("pi-invalid", AgentKind::Pi, "C:/work", &id);
        apply_state_to_launch_spec(&invalid, &mut spec);
        assert!(spec.extra_args.is_empty());
        assert!(mt_core::chat_process::validate(&spec).is_ok());
    }

    #[test]
    fn apply_state_normalizes_empty_models_and_provider_only_pi() {
        let id = new_session_id();
        let mut pi = ChatSessionState::new("pi-empty", AgentKind::Pi, "C:/work");
        pi.model = Some("   ".into());
        pi.provider = Some("openai".into());
        let mut spec = fresh_spec("pi-empty", AgentKind::Pi, "C:/work", &id);
        apply_state_to_launch_spec(&pi, &mut spec);
        assert!(spec.model.is_none());
        assert!(spec.provider.is_none());
        assert!(mt_core::chat_process::validate(&spec).is_ok());

        let mut pi_blank_provider = ChatSessionState::new("pi-provider", AgentKind::Pi, "C:/work");
        pi_blank_provider.model = Some(" gpt ".into());
        pi_blank_provider.provider = Some("   ".into());
        let mut spec = fresh_spec("pi-provider", AgentKind::Pi, "C:/work", &id);
        apply_state_to_launch_spec(&pi_blank_provider, &mut spec);
        assert_eq!(spec.model.as_deref(), Some("gpt"));
        assert!(spec.provider.is_none());
        assert!(mt_core::chat_process::validate(&spec).is_ok());

        let mut claude = ChatSessionState::new("claude-empty", AgentKind::Claude, "C:/work");
        claude.model = Some("  ".into());
        claude.provider = Some("stale".into());
        let mut spec = fresh_spec("claude-empty", AgentKind::Claude, "C:/work", &new_session_id());
        apply_state_to_launch_spec(&claude, &mut spec);
        assert!(spec.model.is_none());
        assert!(spec.provider.is_none());
        assert!(mt_core::chat_process::validate(&spec).is_ok());
    }

    #[test]
    fn default_effort_ladders_match_core_validator_ladders() {
        for agent in AgentKind::ALL {
            let core = mt_core::chat_process::effort_levels(agent.command());
            let bot_agent = match agent {
                AgentKind::Pi => mt_plugin_bots::types::BotAgent::Pi,
                AgentKind::Claude => mt_plugin_bots::types::BotAgent::Claude,
                AgentKind::Codex => mt_plugin_bots::types::BotAgent::Codex,
            };
            assert_eq!(
                bot_agent.allowed_efforts(),
                core,
                "bots ladder mismatch for {}",
                agent.command()
            );
            assert_eq!(
                mt_plugin_workflows::templates::allowed_efforts_for_agent(agent.command()),
                core,
                "workflows plugin ladder mismatch for {}",
                agent.command()
            );
            let wf_ui = mt_gpui_workflows::model::workflow_effort_options_for_agent(agent.command());
            assert_eq!(wf_ui.first().copied(), Some(""));
            assert_eq!(
                &wf_ui[1..],
                core,
                "workflows UI ladder mismatch for {}",
                agent.command()
            );
        }
    }

    #[test]
    fn every_ladder_level_produces_a_valid_launch_spec() {
        for agent in AgentKind::ALL {
            for level in mt_core::chat_process::effort_levels(agent.command()) {
                let mut state = ChatSessionState::new("tab", agent, "C:/work");
                state.effort = Some((*level).to_string());
                let id = new_session_id();
                let mut spec = fresh_spec("tab", agent, "C:/work", &id);
                apply_state_to_launch_spec(&state, &mut spec);
                assert!(
                    mt_core::chat_process::validate(&spec).is_ok(),
                    "{}/{}: {:?}",
                    agent.command(),
                    level,
                    spec
                );
                match agent {
                    AgentKind::Claude => {
                        assert_eq!(spec.extra_args, vec![format!("--effort={level}")]);
                    }
                    AgentKind::Pi => {
                        assert_eq!(
                            spec.extra_args,
                            vec!["--thinking".to_string(), (*level).to_string()]
                        );
                    }
                    AgentKind::Codex => assert!(spec.extra_args.is_empty()),
                }
            }
        }
    }
}
