//! Single source of truth for constructing and validating [`ChatProcessSpec`].
//!
//! All launch surfaces (interactive chat tabs, side chats, forks, bot threads,
//! workflow step viewers, orchestration workers, workflow step runners, and
//! single-turn automations) assemble a [`LaunchSpecInput`] and pass it through
//! [`ValidatedLaunchSpec::build`]. That guarantees:
//! - one canonical agent parser,
//! - one canonical model/provider pairing rule,
//! - one canonical effort/thinking ladder and `extra_args` representation,
//! - one canonical permission mapping (all 6 modes + legacy `full`/`default` + restricted),
//! - and mandatory verification by [`crate::chat_process::validate`] before any
//!   process can be spawned.

use crate::agent_policy::{
    canonical_agent_name, clean_model_and_provider, codex_reasoning_effort_from_args,
    effort_from_args, normalize_effort, normalize_permission_for_policy,
    strip_codex_reasoning_effort_args, strip_effort_args, strip_thinking_args, thinking_from_args,
    with_codex_reasoning_effort_args, with_effort_args, with_thinking_args, DEFAULT_PERMISSION,
};
use crate::chat_process::{validate, ChatProcessSpec};

/// Whether a chat process is driven by an interactive UI surface or runs
/// headlessly in the background.
///
/// Interactive Codex surfaces pass reasoning effort over JSON-RPC
/// (`turn/start` / `thread/settings/update`) and never emit `--effort`.
/// Headless Codex processes (workers, workflow steps, single-turn automations)
/// pass `--config=model_reasoning_effort=<level>` on argv.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LaunchSurface {
    #[default]
    Interactive,
    Headless,
}

/// Structured, unnormalized inputs for building a [`ValidatedLaunchSpec`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchSpecInput {
    pub tab_id: String,
    pub cwd: String,
    /// `pi`, `claude`, or `codex`; `None` defaults to `pi`.
    pub agent: Option<String>,
    pub surface: LaunchSurface,
    /// Permission tier (`manual`, `acceptEdits`, `auto`, `bypassPermissions`,
    /// `plan`, `dontAsk`, or legacy `full`/`default`). Ignored for Pi.
    pub permission: Option<String>,
    /// When true (restricted execution policies such as Look around / Tidy up),
    /// forces `"manual"` on Claude/Codex so restricted runs never bypass prompts.
    pub restricted: bool,
    pub session_file: Option<String>,
    pub session_id: Option<String>,
    pub fork_from: Option<String>,
    pub fresh: Option<bool>,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// When true and `agent == "pi"` with no explicit provider, splits
    /// `"provider/model"` shorthand in `model`.
    pub split_pi_model_prefix: bool,
    /// Primary effort selection (`state.effort`, `worker.effort`, `bot.effort`).
    pub effort: Option<String>,
    /// Secondary Pi thinking level (e.g. legacy `chatThinking`-only records).
    pub thinking_level: Option<String>,
    /// Existing passthrough flags from persisted state or a parent session.
    /// Legacy or foreign `--effort`/`--thinking` tokens are stripped and
    /// canonicalized for the resolved agent.
    pub extra_args: Vec<String>,
    pub bot_id: Option<String>,
}

/// A [`ChatProcessSpec`] proven to have passed [`crate::chat_process::validate`].
///
/// The inner spec cannot be mutated directly, so any consumer receiving a
/// `ValidatedLaunchSpec` (`open_with_channel`, `run_single_turn`, etc.) knows
/// validation has already succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedLaunchSpec(ChatProcessSpec);

impl ValidatedLaunchSpec {
    /// Normalize `input` according to the per-agent SSOT rules and validate the
    /// resulting [`ChatProcessSpec`].
    pub fn build(input: LaunchSpecInput) -> Result<Self, String> {
        let spec = normalize_launch_spec(input)?;
        validate(&spec)?;
        Ok(Self(spec))
    }

    /// Wrap an already-assembled [`ChatProcessSpec`] only if it passes
    /// [`crate::chat_process::validate`] verbatim (without silently rewriting
    /// invalid arguments).
    pub fn try_from_spec(spec: ChatProcessSpec) -> Result<Self, String> {
        validate(&spec)?;
        Ok(Self(spec))
    }

    pub fn spec(&self) -> &ChatProcessSpec {
        &self.0
    }

    pub fn into_spec(self) -> ChatProcessSpec {
        self.0
    }
}

impl AsRef<ChatProcessSpec> for ValidatedLaunchSpec {
    fn as_ref(&self) -> &ChatProcessSpec {
        &self.0
    }
}

impl std::ops::Deref for ValidatedLaunchSpec {
    type Target = ChatProcessSpec;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Normalize a [`LaunchSpecInput`] into a canonical [`ChatProcessSpec`] using
/// the single per-agent rule set (without running [`validate`] yet).
///
/// Prefer [`ValidatedLaunchSpec::build`] at every launch boundary; this helper
/// exists for internal normalization and state-projection callers that still
/// need to inspect fields before launch validation.
pub fn normalize_launch_spec(input: LaunchSpecInput) -> Result<ChatProcessSpec, String> {
    let agent = match input.agent.as_deref() {
        None => "pi",
        Some(raw) => canonical_agent_name(raw)
            .ok_or_else(|| format!("Unknown agent: {raw}"))?,
    };

    let (model, provider) = clean_model_and_provider(
        agent,
        input.model.as_deref(),
        input.provider.as_deref(),
        input.split_pi_model_prefix,
    );

    let permission = match agent {
        "pi" => None,
        _ => {
            let raw = input.permission.as_deref().unwrap_or(DEFAULT_PERMISSION);
            Some(normalize_permission_for_policy(raw, input.restricted).to_string())
        }
    };

    let extra_args = normalize_extra_args(
        agent,
        input.surface,
        input.effort.as_deref(),
        input.thinking_level.as_deref(),
        &input.extra_args,
    );

    let bot_id = input
        .bot_id
        .and_then(|id| (!id.trim().is_empty()).then_some(id));

    Ok(ChatProcessSpec {
        tab_id: input.tab_id,
        cwd: input.cwd,
        agent: Some(agent.to_string()),
        permission,
        session_file: input.session_file,
        session_id: input.session_id,
        fork_from: input.fork_from,
        fresh: input.fresh,
        provider,
        model,
        extra_args,
        bot_id,
    })
}

/// Canonicalize `extra_args` for one agent and launch surface.
pub fn normalize_extra_args(
    agent: &str,
    surface: LaunchSurface,
    effort: Option<&str>,
    thinking_level: Option<&str>,
    existing: &[String],
) -> Vec<String> {
    match canonical_agent_name(agent).unwrap_or("pi") {
        "pi" => {
            let stripped = strip_thinking_args(&strip_effort_args(existing));
            let resolved = normalize_effort("pi", effort)
                .or_else(|| normalize_effort("pi", thinking_level))
                .or_else(|| normalize_effort("pi", thinking_from_args(existing).as_deref()));
            match resolved {
                Some(level) => with_thinking_args(&stripped, &level),
                None => stripped,
            }
        }
        "claude" => {
            let stripped = strip_effort_args(&strip_thinking_args(existing));
            let resolved = normalize_effort("claude", effort)
                .or_else(|| normalize_effort("claude", effort_from_args(existing).as_deref()));
            match resolved {
                Some(level) => with_effort_args(&stripped, &level),
                None => stripped,
            }
        }
        "codex" => {
            let base = strip_thinking_args(&strip_effort_args(existing));
            match surface {
                LaunchSurface::Interactive => base,
                LaunchSurface::Headless => {
                    let stripped = strip_codex_reasoning_effort_args(&base);
                    let resolved = normalize_effort("codex", effort).or_else(|| {
                        normalize_effort(
                            "codex",
                            codex_reasoning_effort_from_args(existing).as_deref(),
                        )
                    });
                    match resolved {
                        Some(level) => with_codex_reasoning_effort_args(&stripped, &level),
                        None => stripped,
                    }
                }
            }
        }
        _ => strip_thinking_args(&strip_effort_args(existing)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_policy::{
        CHAT_PERMISSIONS, CLAUDE_EFFORT_LEVELS, CODEX_EFFORT_LEVELS, PI_EFFORT_LEVELS,
    };

    const CLAUDE_UUID: &str = "11111111-1111-4111-8111-111111111111";

    fn base_input(agent: &str, surface: LaunchSurface) -> LaunchSpecInput {
        LaunchSpecInput {
            tab_id: "tab-1".into(),
            cwd: "C:/work".into(),
            agent: Some(agent.into()),
            surface,
            session_id: Some(if agent == "claude" {
                CLAUDE_UUID.into()
            } else {
                "sess-1".into()
            }),
            fresh: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn build_validates_every_agent_effort_level_across_interactive_and_headless() {
        for surface in [LaunchSurface::Interactive, LaunchSurface::Headless] {
            for level in PI_EFFORT_LEVELS {
                let mut input = base_input("pi", surface);
                input.effort = Some((*level).into());
                let spec = ValidatedLaunchSpec::build(input).expect("pi spec valid");
                assert_eq!(spec.permission, None);
                assert_eq!(
                    spec.extra_args,
                    vec!["--thinking".to_string(), (*level).to_string()]
                );
            }

            for level in CLAUDE_EFFORT_LEVELS {
                let mut input = base_input("claude", surface);
                input.effort = Some((*level).into());
                let spec = ValidatedLaunchSpec::build(input).expect("claude spec valid");
                assert_eq!(spec.permission.as_deref(), Some("acceptEdits"));
                assert_eq!(spec.extra_args, vec![format!("--effort={level}")]);
            }

            for level in CODEX_EFFORT_LEVELS {
                let mut input = base_input("codex", surface);
                input.effort = Some((*level).into());
                let spec = ValidatedLaunchSpec::build(input).expect("codex spec valid");
                assert_eq!(spec.permission.as_deref(), Some("acceptEdits"));
                match surface {
                    LaunchSurface::Interactive => assert!(spec.extra_args.is_empty()),
                    LaunchSurface::Headless => assert_eq!(
                        spec.extra_args,
                        vec![format!("--config=model_reasoning_effort={level}")]
                    ),
                }
            }
        }
    }

    #[test]
    fn build_normalizes_legacy_inputs_and_permissions() {
        // Legacy Pi chatThinking-only + foreign --effort + malformed --thinking=low.
        let mut pi = base_input("pi", LaunchSurface::Interactive);
        pi.thinking_level = Some(" MAX ".into());
        pi.extra_args = vec!["--effort=high".into(), "--thinking=low".into()];
        pi.permission = Some("full".into());
        pi.model = Some("   ".into());
        pi.provider = Some("openai".into());
        let pi_spec = ValidatedLaunchSpec::build(pi).expect("legacy pi normalized");
        assert_eq!(pi_spec.permission, None);
        assert_eq!(pi_spec.model, None);
        assert_eq!(pi_spec.provider, None);
        assert_eq!(
            pi_spec.extra_args,
            vec!["--thinking".to_string(), "max".to_string()]
        );

        // Legacy Claude two-token `--effort max` + `full` permission + stray provider.
        let mut claude = base_input("claude", LaunchSurface::Interactive);
        claude.extra_args = vec!["--effort".into(), "max".into(), "--thinking".into(), "high".into()];
        claude.permission = Some("full".into());
        claude.provider = Some("anthropic".into());
        claude.model = Some(" claude-opus ".into());
        let claude_spec = ValidatedLaunchSpec::build(claude).expect("legacy claude normalized");
        assert_eq!(claude_spec.permission.as_deref(), Some("bypassPermissions"));
        assert_eq!(claude_spec.provider, None);
        assert_eq!(claude_spec.model.as_deref(), Some("claude-opus"));
        assert_eq!(claude_spec.extra_args, vec!["--effort=max".to_string()]);

        // All 6 canonical modes + legacy `default` + restricted override.
        for mode in CHAT_PERMISSIONS {
            let mut input = base_input("claude", LaunchSurface::Headless);
            input.permission = Some((*mode).into());
            let spec = ValidatedLaunchSpec::build(input).expect("canonical mode valid");
            assert_eq!(spec.permission.as_deref(), Some(*mode));
        }

        let mut restricted = base_input("codex", LaunchSurface::Headless);
        restricted.permission = Some("full".into());
        restricted.restricted = true;
        restricted.effort = Some("max".into()); // invalid for Codex -> dropped
        let restricted_spec = ValidatedLaunchSpec::build(restricted).expect("restricted codex valid");
        assert_eq!(restricted_spec.permission.as_deref(), Some("manual"));
        assert!(restricted_spec.extra_args.is_empty());
    }

    #[test]
    fn build_and_try_from_spec_explicitly_reject_invalid_specs() {
        let mut unknown_agent = base_input("pi", LaunchSurface::Interactive);
        unknown_agent.agent = Some("gemini".into());
        assert!(ValidatedLaunchSpec::build(unknown_agent).is_err());

        let mut bad_claude_id = base_input("claude", LaunchSurface::Interactive);
        bad_claude_id.session_id = Some("not-a-uuid".into());
        assert!(ValidatedLaunchSpec::build(bad_claude_id).is_err());

        let mut reserved_flag = base_input("claude", LaunchSurface::Interactive);
        reserved_flag.extra_args = vec!["--print".into()];
        assert!(ValidatedLaunchSpec::build(reserved_flag).is_err());

        let mut claude_session_file = base_input("claude", LaunchSurface::Interactive);
        claude_session_file.session_file = Some("C:/tmp/a.jsonl".into());
        assert!(ValidatedLaunchSpec::build(claude_session_file).is_err());

        let mut empty_cwd = base_input("pi", LaunchSurface::Interactive);
        empty_cwd.cwd = "   ".into();
        assert!(ValidatedLaunchSpec::build(empty_cwd).is_err());

        // Raw try_from_spec rejects invalid effort without silently dropping it.
        let mut raw = ValidatedLaunchSpec::build(base_input("claude", LaunchSurface::Interactive))
            .unwrap()
            .into_spec();
        raw.extra_args = vec!["--effort=bogus".into()];
        assert!(ValidatedLaunchSpec::try_from_spec(raw).is_err());
    }
}
