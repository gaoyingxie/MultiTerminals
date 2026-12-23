//! Per-agent effort options and validation for Bots forms.

use mt_plugin_bots::types::{validate_bot_effort, BotAgent};

pub const EFFORT_OPTIONS: [(&str, &str); 9] = [
    ("", "Default"),
    ("off", "Off"),
    ("none", "None"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "XHigh"),
    ("max", "Max"),
];

fn effort_option_label(level: &str) -> &'static str {
    match level {
        "off" => "Off",
        "none" => "None",
        "minimal" => "Minimal",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "XHigh",
        "max" => "Max",
        _ => "Default",
    }
}

/// Effort options valid for the selected agent (including "Default" = empty).
pub fn effort_options_for_agent(agent: BotAgent) -> Vec<(&'static str, &'static str)> {
    std::iter::once(("", "Default"))
        .chain(
            agent
                .allowed_efforts()
                .iter()
                .map(|level| (*level, effort_option_label(level))),
        )
        .collect()
}

pub fn effort_label(value: &str) -> &str {
    EFFORT_OPTIONS
        .iter()
        .find(|(v, _)| *v == value)
        .map(|(_, l)| *l)
        .unwrap_or(value)
}

pub fn next_effort(value: &str) -> &'static str {
    let idx = EFFORT_OPTIONS
        .iter()
        .position(|(v, _)| *v == value)
        .unwrap_or(0);
    EFFORT_OPTIONS[(idx + 1) % EFFORT_OPTIONS.len()].0
}

pub fn next_effort_for_agent(agent: BotAgent, value: &str) -> &'static str {
    let allowed = agent.allowed_efforts();
    let current = value.trim();
    if current.is_empty() {
        return allowed.first().copied().unwrap_or("");
    }
    let Some(pos) = allowed.iter().position(|v| *v == current) else {
        return "";
    };
    allowed.get(pos + 1).copied().unwrap_or("")
}

/// Validate against the union of all agent ladders for callers that do not
/// know the agent. Agent-bound form actions must use [`validate_effort_for_agent`].
pub fn validate_effort(raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let lower = trimmed.to_ascii_lowercase();
    if EFFORT_OPTIONS
        .iter()
        .any(|(v, _)| !v.is_empty() && *v == lower)
    {
        Ok(Some(lower))
    } else {
        Err(format!(
            "Unsupported effort \"{trimmed}\". Choose one of: {}.",
            EFFORT_OPTIONS
                .iter()
                .filter(|(v, _)| !v.is_empty())
                .map(|(v, _)| *v)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// Validate an effort value against the selected agent's CLI ladder.
pub fn validate_effort_for_agent(
    agent: BotAgent,
    raw: &str,
) -> Result<Option<String>, String> {
    validate_bot_effort(agent, raw)
}
