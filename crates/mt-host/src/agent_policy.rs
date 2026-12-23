//! Single source of truth for per-agent CLI effort ladders, permission modes,
//! model/provider pairing, and effort/thinking argv token helpers.
//!
//! Hosted in `mt-host` so `mt-core`, plugins (`mt-plugin-bots`,
//! `mt-plugin-workflows`), and GPUI crates all share one canonical table
//! without crossing crate dependency boundaries.

/// Supported coding agents across chat, workers, bots, and workflows.
pub const ALLOWED_AGENTS: &[&str] = &["pi", "claude", "codex"];

/// Canonical permission modes accepted by Claude Code and translated by Codex.
pub const CHAT_PERMISSIONS: &[&str] = &[
    "manual",
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "plan",
    "dontAsk",
];

/// Default safe permission mode when a caller omits or supplies an unknown tier.
pub const DEFAULT_PERMISSION: &str = "acceptEdits";

/// Reasoning-effort ladders in each CLI's own words.
pub const PI_EFFORT_LEVELS: &[&str] = &[
    "off", "minimal", "low", "medium", "high", "xhigh", "max",
];
pub const CLAUDE_EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
pub const CODEX_EFFORT_LEVELS: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh",
];

/// Union of every effort token accepted by at least one supported agent.
pub const ALL_EFFORT_LEVELS: &[&str] = &[
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

/// Canonicalize an agent identifier (`pi` | `claude` | `codex`), trimming and
/// lowercasing. Returns `None` for unrecognized names.
pub fn canonical_agent_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pi" => Some("pi"),
        "claude" => Some("claude"),
        "codex" => Some("codex"),
        _ => None,
    }
}

/// Accepted effort levels for an agent name (`pi` is the fallback for
/// backwards-compatible callers).
pub fn effort_levels(agent: &str) -> &'static [&'static str] {
    match agent.trim().to_ascii_lowercase().as_str() {
        "claude" => CLAUDE_EFFORT_LEVELS,
        "codex" => CODEX_EFFORT_LEVELS,
        _ => PI_EFFORT_LEVELS,
    }
}

/// Accepted effort levels for a strictly recognized agent (`&[]` if unknown).
pub fn strict_effort_levels(agent: &str) -> &'static [&'static str] {
    match canonical_agent_name(agent) {
        Some("claude") => CLAUDE_EFFORT_LEVELS,
        Some("codex") => CODEX_EFFORT_LEVELS,
        Some("pi") => PI_EFFORT_LEVELS,
        _ => &[],
    }
}

/// Trim/lowercase a persisted or UI effort selection, returning `None` when it
/// is empty or outside the agent's ladder.
pub fn normalize_effort(agent: &str, raw: Option<&str>) -> Option<String> {
    let level = raw?.trim();
    if level.is_empty() {
        return None;
    }
    let lower = level.to_ascii_lowercase();
    effort_levels(agent)
        .contains(&lower.as_str())
        .then_some(lower)
}

/// Validate a user/API-supplied effort value against the agent's ladder.
/// Empty/whitespace -> `Ok(None)`; unknown or cross-agent level -> `Err`.
pub fn validate_effort(agent: &str, raw: &str) -> Result<Option<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let lower = trimmed.to_ascii_lowercase();
    let allowed = effort_levels(agent);
    if allowed.contains(&lower.as_str()) {
        Ok(Some(lower))
    } else {
        Err(format!(
            "Unsupported effort \"{trimmed}\" for agent '{}'. Choose one of: {}.",
            agent.trim(),
            allowed.join(", ")
        ))
    }
}

/// Normalize a persisted or legacy permission tier into one of the 6 canonical
/// `CHAT_PERMISSIONS` modes.
///
/// Legacy mappings: `"full"` -> `"bypassPermissions"`, `"default"` -> `"acceptEdits"`.
/// Unknown or blank values fall back to `"acceptEdits"`.
pub fn normalize_permission(raw: &str) -> &'static str {
    match raw.trim() {
        "full" | "bypassPermissions" => "bypassPermissions",
        "manual" => "manual",
        "auto" => "auto",
        "plan" => "plan",
        "dontAsk" => "dontAsk",
        "acceptEdits" | "default" => "acceptEdits",
        _ => DEFAULT_PERMISSION,
    }
}

/// Normalize a permission tier under an execution policy: restricted runs
/// (Look around / Tidy up) MUST never bypass prompts and always force `"manual"`.
pub fn normalize_permission_for_policy(raw: &str, restricted: bool) -> &'static str {
    if restricted {
        "manual"
    } else {
        normalize_permission(raw)
    }
}

/// Strictly validate a newly written permission mode. Legacy aliases (`full`,
/// `default`) are rejected on new writes and only normalized when reading or
/// running existing records.
pub fn validate_permission(raw: &str) -> Result<&'static str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Permission mode is required.".into());
    }
    CHAT_PERMISSIONS
        .iter()
        .copied()
        .find(|mode| *mode == trimmed)
        .ok_or_else(|| {
            format!(
                "Unsupported permission mode \"{trimmed}\". Choose one of: {}.",
                CHAT_PERMISSIONS.join(", ")
            )
        })
}

/// Trim a model id, collapsing empty/whitespace-only values to `None`.
pub fn clean_model(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Pi is the only agent whose provider is a launch flag, and only alongside a
/// non-empty model. Non-Pi agents or missing models always clear provider.
pub fn clean_provider(agent: &str, model: Option<&str>, provider: Option<&str>) -> Option<String> {
    let is_pi = canonical_agent_name(agent).unwrap_or("pi") == "pi";
    if !is_pi || !model.is_some_and(|value| !value.trim().is_empty()) {
        return None;
    }
    provider
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Normalize `(model, provider)` for `agent`.
///
/// When `split_pi_prefix` is true and `agent == "pi"` with no explicit
/// provider, `"provider/model"` shorthand in `model` is split into
/// `(Some(model), Some(provider))`.
pub fn clean_model_and_provider(
    agent: &str,
    model: Option<&str>,
    provider: Option<&str>,
    split_pi_prefix: bool,
) -> (Option<String>, Option<String>) {
    let is_pi = canonical_agent_name(agent).unwrap_or("pi") == "pi";
    let mut clean_m = clean_model(model);
    let mut clean_p = provider
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    if is_pi && split_pi_prefix && clean_p.is_none() {
        if let Some(raw_model) = clean_m.as_deref() {
            if let Some((prov, rest)) = raw_model.split_once('/') {
                let prov = prov.trim();
                let rest = rest.trim();
                if !prov.is_empty() && !rest.is_empty() {
                    clean_p = Some(prov.to_string());
                    clean_m = Some(rest.to_string());
                }
            }
        }
    }

    let final_p = clean_provider(agent, clean_m.as_deref(), clean_p.as_deref());
    (clean_m, final_p)
}

/// Remove every `--effort=<level>` and legacy `--effort <level>` form.
pub fn strip_effort_args(existing: &[String]) -> Vec<String> {
    let mut extra = Vec::new();
    let mut index = 0usize;
    while index < existing.len() {
        let arg = &existing[index];
        if arg == "--effort" {
            if existing
                .get(index + 1)
                .is_some_and(|next| !next.starts_with('-'))
            {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if arg.starts_with("--effort=") {
            index += 1;
            continue;
        }
        extra.push(arg.clone());
        index += 1;
    }
    extra
}

/// Remove every `--thinking <level>` and `--thinking=<level>` form.
pub fn strip_thinking_args(existing: &[String]) -> Vec<String> {
    let mut extra = Vec::new();
    let mut index = 0usize;
    while index < existing.len() {
        let arg = &existing[index];
        if arg == "--thinking" {
            if existing
                .get(index + 1)
                .is_some_and(|next| !next.starts_with('-'))
            {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }
        if arg.starts_with("--thinking=") {
            index += 1;
            continue;
        }
        extra.push(arg.clone());
        index += 1;
    }
    extra
}

/// Remove every `--config=model_reasoning_effort=<level>` entry.
pub fn strip_codex_reasoning_effort_args(existing: &[String]) -> Vec<String> {
    existing
        .iter()
        .filter(|arg| !arg.starts_with("--config=model_reasoning_effort="))
        .cloned()
        .collect()
}

/// Read `--effort=<level>` or legacy `--effort <level>` back from extra args.
pub fn effort_from_args(args: &[String]) -> Option<String> {
    for (index, arg) in args.iter().enumerate() {
        if let Some(level) = arg.strip_prefix("--effort=") {
            let level = level.trim();
            if !level.is_empty() {
                return Some(level.to_string());
            }
        } else if arg == "--effort" {
            if let Some(level) = args.get(index + 1).map(|value| value.trim()) {
                if !level.is_empty() && !level.starts_with('-') {
                    return Some(level.to_string());
                }
            }
        }
    }
    None
}

/// Read `--thinking <level>` or legacy `--thinking=<level>` back from extra args.
pub fn thinking_from_args(args: &[String]) -> Option<String> {
    for (index, arg) in args.iter().enumerate() {
        if let Some(level) = arg.strip_prefix("--thinking=") {
            let level = level.trim();
            if !level.is_empty() {
                return Some(level.to_string());
            }
        } else if arg == "--thinking" {
            if let Some(level) = args.get(index + 1).map(|value| value.trim()) {
                if !level.is_empty() && !level.starts_with('-') {
                    return Some(level.to_string());
                }
            }
        }
    }
    None
}

/// Read `--config=model_reasoning_effort=<level>` back from extra args.
pub fn codex_reasoning_effort_from_args(args: &[String]) -> Option<String> {
    for arg in args {
        if let Some(level) = arg.strip_prefix("--config=model_reasoning_effort=") {
            let level = level.trim();
            if !level.is_empty() {
                return Some(level.to_string());
            }
        }
    }
    None
}

/// Append or replace Claude's canonical `--effort=<level>` flag.
pub fn with_effort_args(existing: &[String], level: &str) -> Vec<String> {
    let mut extra = strip_effort_args(existing);
    let trimmed = level.trim();
    if !trimmed.is_empty() {
        extra.push(format!("--effort={trimmed}"));
    }
    extra
}

/// Append or replace Pi's canonical two-token `--thinking <level>` flag.
pub fn with_thinking_args(existing: &[String], level: &str) -> Vec<String> {
    let mut extra = strip_thinking_args(existing);
    let trimmed = level.trim();
    if !trimmed.is_empty() {
        extra.push("--thinking".to_string());
        extra.push(trimmed.to_string());
    }
    extra
}

/// Append or replace Codex's headless `--config=model_reasoning_effort=<level>` flag.
pub fn with_codex_reasoning_effort_args(existing: &[String], level: &str) -> Vec<String> {
    let mut extra = strip_codex_reasoning_effort_args(existing);
    let trimmed = level.trim();
    if !trimmed.is_empty() {
        extra.push(format!("--config=model_reasoning_effort={trimmed}"));
    }
    extra
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladders_and_permissions_are_canonical() {
        assert_eq!(
            PI_EFFORT_LEVELS,
            &["off", "minimal", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            CLAUDE_EFFORT_LEVELS,
            &["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            CODEX_EFFORT_LEVELS,
            &["none", "minimal", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(
            CHAT_PERMISSIONS,
            &[
                "manual",
                "acceptEdits",
                "auto",
                "bypassPermissions",
                "plan",
                "dontAsk"
            ]
        );
    }

    #[test]
    fn permission_normalization_and_validation_match_contract() {
        for mode in CHAT_PERMISSIONS {
            assert_eq!(normalize_permission(mode), *mode);
            assert_eq!(validate_permission(mode).unwrap(), *mode);
            assert_eq!(normalize_permission_for_policy(mode, true), "manual");
        }
        assert_eq!(normalize_permission("full"), "bypassPermissions");
        assert_eq!(normalize_permission(" default "), "acceptEdits");
        assert_eq!(normalize_permission("bogus"), "acceptEdits");
        assert_eq!(normalize_permission_for_policy("full", true), "manual");
        assert!(validate_permission("full").is_err());
        assert!(validate_permission("default").is_err());
        assert!(validate_permission("").is_err());
    }

    #[test]
    fn effort_normalization_and_validation_are_per_agent() {
        assert_eq!(normalize_effort("claude", Some(" XHIGH ")).as_deref(), Some("xhigh"));
        assert_eq!(normalize_effort("claude", Some("off")), None);
        assert_eq!(normalize_effort("codex", Some("max")), None);
        assert_eq!(normalize_effort("codex", Some("none")).as_deref(), Some("none"));
        assert_eq!(normalize_effort("pi", Some("off")).as_deref(), Some("off"));
        assert_eq!(normalize_effort("pi", Some("none")), None);
        assert!(validate_effort("codex", "max").is_err());
        assert_eq!(validate_effort("codex", "   ").unwrap(), None);
        assert_eq!(validate_effort("claude", "MAX").unwrap().as_deref(), Some("max"));
    }

    #[test]
    fn model_and_provider_pairing_enforces_pi_only_provider() {
        assert_eq!(
            clean_model_and_provider("pi", Some("  "), Some("openai"), false),
            (None, None)
        );
        assert_eq!(
            clean_model_and_provider("pi", Some(" gpt "), Some(" openai "), false),
            (Some("gpt".into()), Some("openai".into()))
        );
        assert_eq!(
            clean_model_and_provider("pi", Some("anthropic/claude-opus"), None, true),
            (Some("claude-opus".into()), Some("anthropic".into()))
        );
        assert_eq!(
            clean_model_and_provider("claude", Some("claude-opus"), Some("anthropic"), true),
            (Some("claude-opus".into()), None)
        );
        assert_eq!(
            clean_model_and_provider("codex", Some("gpt-5"), Some("openai"), true),
            (Some("gpt-5".into()), None)
        );
    }

    #[test]
    fn argv_helpers_handle_legacy_and_canonical_forms() {
        let legacy = vec!["--effort".into(), "low".into(), "--x".into()];
        assert_eq!(effort_from_args(&legacy).as_deref(), Some("low"));
        assert_eq!(
            with_effort_args(&legacy, " high "),
            vec!["--x".to_string(), "--effort=high".to_string()]
        );

        let pi_legacy = vec!["--thinking=low".into(), "--x".into()];
        assert_eq!(thinking_from_args(&pi_legacy).as_deref(), Some("low"));
        assert_eq!(
            with_thinking_args(&pi_legacy, " max "),
            vec!["--x".to_string(), "--thinking".to_string(), "max".to_string()]
        );

        let codex = vec!["--config=model_reasoning_effort=low".into(), "--x".into()];
        assert_eq!(
            codex_reasoning_effort_from_args(&codex).as_deref(),
            Some("low")
        );
        assert_eq!(
            with_codex_reasoning_effort_args(&codex, "xhigh"),
            vec![
                "--x".to_string(),
                "--config=model_reasoning_effort=xhigh".to_string()
            ]
        );
    }
}
