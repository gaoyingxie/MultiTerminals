//! Canonical coding-agent identifier shared across `mt-core`, plugins, and GPUI crates.
//!
//! Replaces scattered `"pi" | "claude" | "codex"` string matching and duplicate enums
//! with a single strongly-typed enum backed by [`crate::agent_policy`].

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::agent_policy;

/// Canonical set of coding agents supported by MultiTerminals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Pi,
    Claude,
    Codex,
}

/// Error returned when parsing an unrecognized agent identifier into [`AgentKind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseAgentKindError {
    raw: String,
}

impl ParseAgentKindError {
    /// The unrecognized input string that failed to parse.
    pub fn input(&self) -> &str {
        &self.raw
    }
}

impl fmt::Display for ParseAgentKindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unsupported agent {:?}; expected one of: {}",
            self.raw.trim(),
            agent_policy::ALLOWED_AGENTS.join(", ")
        )
    }
}

impl std::error::Error for ParseAgentKindError {}

impl AgentKind {
    /// Every supported agent in canonical display order.
    pub const ALL: [AgentKind; 3] = [AgentKind::Pi, AgentKind::Claude, AgentKind::Codex];

    /// Canonical lowercase CLI / wire identifier (`"pi"`, `"claude"`, `"codex"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    /// CLI executable name for this agent (alias for [`Self::as_str`]).
    pub const fn command(self) -> &'static str {
        self.as_str()
    }

    /// Human-readable UI label (`"Pi"`, `"Claude"`, `"Codex"`).
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Pi => "Pi",
            Self::Claude => "Claude",
            Self::Codex => "Codex",
        }
    }

    /// Parse a case-insensitive, whitespace-trimmed agent identifier.
    ///
    /// Delegates to [`agent_policy::canonical_agent_name`] so string normalization stays
    /// single-sourced.
    pub fn parse(raw: &str) -> Option<Self> {
        match agent_policy::canonical_agent_name(raw)? {
            "pi" => Some(Self::Pi),
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }

    /// Accepted reasoning-effort ladder for this agent.
    pub fn effort_levels(self) -> &'static [&'static str] {
        match self {
            Self::Pi => agent_policy::PI_EFFORT_LEVELS,
            Self::Claude => agent_policy::CLAUDE_EFFORT_LEVELS,
            Self::Codex => agent_policy::CODEX_EFFORT_LEVELS,
        }
    }

    /// Trim and lowercase an effort selection, dropping values outside this agent's ladder.
    pub fn normalize_effort(self, raw: Option<&str>) -> Option<String> {
        agent_policy::normalize_effort(self.as_str(), raw)
    }

    /// Strictly validate a user/API-supplied effort value against this agent's ladder.
    pub fn validate_effort(self, raw: &str) -> Result<Option<String>, String> {
        agent_policy::validate_effort(self.as_str(), raw)
    }

    /// Default permission mode handed to a fresh launch spec (`None` for Pi, which rejects
    /// permission flags; `Some("acceptEdits")` for Claude and Codex).
    pub const fn default_permission(self) -> Option<&'static str> {
        match self {
            Self::Pi => None,
            Self::Claude | Self::Codex => Some(agent_policy::DEFAULT_PERMISSION),
        }
    }

    /// True when the agent accepts an explicit `--provider` CLI flag alongside `--model`.
    pub const fn supports_provider_flag(self) -> bool {
        matches!(self, Self::Pi)
    }

    /// True when MCP status can be queried live over the agent's control channel.
    pub const fn supports_live_mcp(self) -> bool {
        matches!(self, Self::Claude)
    }

    /// Clean an optional provider value under this agent's pairing rules.
    pub fn clean_provider(self, model: Option<&str>, provider: Option<&str>) -> Option<String> {
        agent_policy::clean_provider(self.as_str(), model, provider)
    }

    /// Normalize `(model, provider)` according to this agent's rules.
    pub fn clean_model_and_provider(
        self,
        model: Option<&str>,
        provider: Option<&str>,
        split_pi_prefix: bool,
    ) -> (Option<String>, Option<String>) {
        agent_policy::clean_model_and_provider(self.as_str(), model, provider, split_pi_prefix)
    }

    /// Remove this agent's reasoning-effort / thinking CLI flags from `existing`.
    pub fn strip_effort_args(self, existing: &[String]) -> Vec<String> {
        match self {
            Self::Pi => agent_policy::strip_thinking_args(existing),
            Self::Claude => agent_policy::strip_effort_args(existing),
            Self::Codex => agent_policy::strip_codex_reasoning_effort_args(existing),
        }
    }

    /// Extract this agent's reasoning-effort / thinking level from CLI argv, if present.
    pub fn effort_from_args(self, args: &[String]) -> Option<String> {
        match self {
            Self::Pi => agent_policy::thinking_from_args(args),
            Self::Claude => agent_policy::effort_from_args(args),
            Self::Codex => agent_policy::codex_reasoning_effort_from_args(args),
        }
    }

    /// Replace or append this agent's canonical reasoning-effort / thinking CLI flags.
    pub fn with_effort_args(self, existing: &[String], level: &str) -> Vec<String> {
        match self {
            Self::Pi => agent_policy::with_thinking_args(existing, level),
            Self::Claude => agent_policy::with_effort_args(existing, level),
            Self::Codex => agent_policy::with_codex_reasoning_effort_args(existing, level),
        }
    }
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for AgentKind {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<AgentKind> for &'static str {
    fn from(kind: AgentKind) -> Self {
        kind.as_str()
    }
}

impl FromStr for AgentKind {
    type Err = ParseAgentKindError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| ParseAgentKindError {
            raw: s.to_string(),
        })
    }
}

impl TryFrom<&str> for AgentKind {
    type Error = ParseAgentKindError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl TryFrom<String> for AgentKind {
    type Error = ParseAgentKindError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_variants_align_with_agent_policy_table() {
        let names: Vec<&str> = AgentKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(names.as_slice(), agent_policy::ALLOWED_AGENTS);

        for kind in AgentKind::ALL {
            assert_eq!(kind.command(), kind.as_str());
            assert_eq!(kind.to_string(), kind.as_str());
            assert_eq!(kind.as_ref(), kind.as_str());
            assert_eq!(<&str>::from(kind), kind.as_str());
            assert_eq!(AgentKind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.as_str().parse::<AgentKind>().unwrap(), kind);
            assert_eq!(
                kind.effort_levels(),
                agent_policy::strict_effort_levels(kind.as_str())
            );
        }
    }

    #[test]
    fn parse_and_from_str_handle_case_whitespace_and_errors() {
        assert_eq!(AgentKind::parse("  PI "), Some(AgentKind::Pi));
        assert_eq!(AgentKind::parse("Claude"), Some(AgentKind::Claude));
        assert_eq!(AgentKind::parse("\tCODEX\n"), Some(AgentKind::Codex));
        assert_eq!(AgentKind::parse(""), None);
        assert_eq!(AgentKind::parse("gemini"), None);

        let err = "unknown-agent".parse::<AgentKind>().unwrap_err();
        assert_eq!(err.input(), "unknown-agent");
        assert!(err.to_string().contains("unknown-agent"));
        assert!(err.to_string().contains("pi, claude, codex"));

        assert_eq!(AgentKind::try_from("claude").unwrap(), AgentKind::Claude);
        assert_eq!(
            AgentKind::try_from("codex".to_string()).unwrap(),
            AgentKind::Codex
        );
    }

    #[test]
    fn serde_roundtrips_lowercase_and_rejects_unknown() {
        assert_eq!(serde_json::to_string(&AgentKind::Pi).unwrap(), "\"pi\"");
        assert_eq!(
            serde_json::to_string(&AgentKind::Claude).unwrap(),
            "\"claude\""
        );
        assert_eq!(
            serde_json::to_string(&AgentKind::Codex).unwrap(),
            "\"codex\""
        );

        assert_eq!(
            serde_json::from_str::<AgentKind>("\"pi\"").unwrap(),
            AgentKind::Pi
        );
        assert_eq!(
            serde_json::from_str::<AgentKind>("\"claude\"").unwrap(),
            AgentKind::Claude
        );
        assert_eq!(
            serde_json::from_str::<AgentKind>("\"codex\"").unwrap(),
            AgentKind::Codex
        );
        assert!(serde_json::from_str::<AgentKind>("\"Pi\"").is_err());
        assert!(serde_json::from_str::<AgentKind>("\"other\"").is_err());
    }

    #[test]
    fn display_names_and_capabilities_match_contract() {
        assert_eq!(AgentKind::Pi.display_name(), "Pi");
        assert_eq!(AgentKind::Claude.display_name(), "Claude");
        assert_eq!(AgentKind::Codex.display_name(), "Codex");

        assert_eq!(AgentKind::Pi.default_permission(), None);
        assert_eq!(
            AgentKind::Claude.default_permission(),
            Some(agent_policy::DEFAULT_PERMISSION)
        );
        assert_eq!(
            AgentKind::Codex.default_permission(),
            Some(agent_policy::DEFAULT_PERMISSION)
        );

        assert!(AgentKind::Pi.supports_provider_flag());
        assert!(!AgentKind::Claude.supports_provider_flag());
        assert!(!AgentKind::Codex.supports_provider_flag());

        assert!(!AgentKind::Pi.supports_live_mcp());
        assert!(AgentKind::Claude.supports_live_mcp());
        assert!(!AgentKind::Codex.supports_live_mcp());
    }

    #[test]
    fn policy_and_argv_helpers_delegate_cleanly() {
        assert_eq!(
            AgentKind::Pi.normalize_effort(Some("OFF")).as_deref(),
            Some("off")
        );
        assert_eq!(AgentKind::Claude.normalize_effort(Some("off")), None);
        assert!(AgentKind::Codex.validate_effort("max").is_err());
        assert_eq!(
            AgentKind::Codex.validate_effort("HIGH").unwrap().as_deref(),
            Some("high")
        );

        assert_eq!(
            AgentKind::Pi.clean_model_and_provider(Some("anthropic/claude"), None, true),
            (Some("claude".into()), Some("anthropic".into()))
        );
        assert_eq!(
            AgentKind::Claude.clean_model_and_provider(
                Some("claude-opus"),
                Some("anthropic"),
                true
            ),
            (Some("claude-opus".into()), None)
        );

        let pi_args = AgentKind::Pi.with_effort_args(&["--foo".into()], "high");
        assert_eq!(
            pi_args,
            vec!["--foo".to_string(), "--thinking".into(), "high".into()]
        );
        assert_eq!(
            AgentKind::Pi.effort_from_args(&pi_args).as_deref(),
            Some("high")
        );
        assert_eq!(
            AgentKind::Pi.strip_effort_args(&pi_args),
            vec!["--foo".to_string()]
        );

        let claude_args = AgentKind::Claude.with_effort_args(&["--foo".into()], "max");
        assert_eq!(
            claude_args,
            vec!["--foo".to_string(), "--effort=max".into()]
        );
        assert_eq!(
            AgentKind::Claude.effort_from_args(&claude_args).as_deref(),
            Some("max")
        );

        let codex_args = AgentKind::Codex.with_effort_args(&["--foo".into()], "xhigh");
        assert_eq!(
            codex_args,
            vec![
                "--foo".to_string(),
                "--config=model_reasoning_effort=xhigh".into()
            ]
        );
        assert_eq!(
            AgentKind::Codex.effort_from_args(&codex_args).as_deref(),
            Some("xhigh")
        );
    }
}
