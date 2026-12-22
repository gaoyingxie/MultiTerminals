//! Local Event Triggers form validation, filtering, and status summaries.
//! Ported from `src/plugins/bots/triggers-model.ts`.

use mt_plugin_bots::types::{BotTrigger, BotTriggerAction, BotTriggerCreateInput, BotTriggerKind};

pub const DEFAULT_TRIGGER_COOLDOWN_SECS: u64 = 900;
pub const MIN_TRIGGER_COOLDOWN_SECS: u64 = 60;
pub const MAX_TRIGGER_COOLDOWN_SECS: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerKindMeta {
    pub kind: BotTriggerKind,
    pub label: &'static str,
    pub short_label: &'static str,
    pub description: &'static str,
    pub pattern_label: &'static str,
    pub pattern_placeholder: &'static str,
    pub default_title: &'static str,
    pub default_prompt: &'static str,
}

pub const BOT_TRIGGER_KINDS: [TriggerKindMeta; 4] = [
    TriggerKindMeta {
        kind: BotTriggerKind::UnmergedWorktree,
        label: "Unmerged Worktree",
        short_label: "Worktree",
        description: "Fires when local branches or worktrees remain unmerged against HEAD.",
        pattern_label: "Branch prefix or filter (optional)",
        pattern_placeholder: "mt-worker/ or feature/ (blank watches all unmerged)",
        default_title: "Review unmerged worktrees",
        default_prompt:
            "Inspect the unmerged local branches/worktrees, check diff safety and test status, and summarize next steps.",
    },
    TriggerKindMeta {
        kind: BotTriggerKind::CiFailure,
        label: "CI Failure (gh)",
        short_label: "CI Fail",
        description: "Watches local GitHub CLI workflow runs and fires when a completed run fails.",
        pattern_label: "Workflow or branch filter (optional)",
        pattern_placeholder: "CI or main (blank watches all workflows)",
        default_title: "Triage failed CI run",
        default_prompt:
            "Inspect the failed GitHub Actions run via local gh CLI, diagnose the root cause, and propose or apply a fix.",
    },
    TriggerKindMeta {
        kind: BotTriggerKind::PrReviewComment,
        label: "PR Review / Comment (gh)",
        short_label: "PR Review",
        description:
            "Watches open GitHub PRs via local gh CLI for new review comments or changes requested.",
        pattern_label: "Branch or title filter (optional)",
        pattern_placeholder: "feat/ or PR title keyword (blank watches all open PRs)",
        default_title: "Address new PR feedback",
        default_prompt:
            "Check the updated PR reviews/comments via local gh CLI, summarize requested changes, and draft updates.",
    },
    TriggerKindMeta {
        kind: BotTriggerKind::FileChange,
        label: "File Change",
        short_label: "Files",
        description: "Establishes a local snapshot baseline and fires when matching files change.",
        pattern_label: "Glob or path filter (optional)",
        pattern_placeholder: "*.ts, src/**/*.rs, package.json (blank watches repo files)",
        default_title: "React to local file changes",
        default_prompt:
            "Inspect the changed local files, verify impact on build/tests, and report any follow-up work.",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerActionMeta {
    pub action: BotTriggerAction,
    pub label: &'static str,
    pub description: &'static str,
}

pub const BOT_TRIGGER_ACTIONS: [TriggerActionMeta; 2] = [
    TriggerActionMeta {
        action: BotTriggerAction::RunAutomation,
        label: "Run Bot",
        description: "Start an immediate Bot run with the matched event context.",
    },
    TriggerActionMeta {
        action: BotTriggerAction::CreateSuggestion,
        label: "Add to Up next",
        description: "Queue a deduplicated suggestion card without auto-running.",
    },
];

pub const TRIGGER_COOLDOWN_PRESETS: [(u64, &str); 6] = [
    (60, "1m"),
    (300, "5m"),
    (900, "15m"),
    (1800, "30m"),
    (3600, "1h"),
    (14_400, "4h"),
];

pub fn trigger_kind_meta(kind: BotTriggerKind) -> TriggerKindMeta {
    BOT_TRIGGER_KINDS
        .iter()
        .copied()
        .find(|meta| meta.kind == kind)
        .unwrap_or(BOT_TRIGGER_KINDS[0])
}

pub fn trigger_action_meta(action: BotTriggerAction) -> TriggerActionMeta {
    BOT_TRIGGER_ACTIONS
        .iter()
        .copied()
        .find(|meta| meta.action == action)
        .unwrap_or(BOT_TRIGGER_ACTIONS[0])
}

pub fn format_trigger_cooldown(secs: u64) -> String {
    if secs == 0 {
        return "0s".to_string();
    }
    if secs < 60 {
        return format!("{secs}s");
    }
    if secs < 3600 {
        let mins = secs / 60;
        let rem = secs % 60;
        return if rem == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem}s")
        };
    }
    if secs < 86_400 {
        let hours = secs / 3600;
        let mins = (secs % 3600) / 60;
        return if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        };
    }
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    if hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {hours}h")
    }
}

pub fn parse_cooldown_input(
    raw: &str,
    fallback: u64,
) -> Result<u64, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let secs = if trimmed.is_empty() {
        fallback
    } else {
        let (num_part, unit) = split_number_unit(&trimmed);
        if num_part.is_empty() || !num_part.chars().all(|c| c.is_ascii_digit()) {
            return Err("Cooldown must be seconds or a duration like 5m, 15m, or 1h.".into());
        }
        let num: u64 = num_part
            .parse()
            .map_err(|_| "Cooldown must be seconds or a duration like 5m, 15m, or 1h.".to_string())?;
        let unit = unit.to_ascii_lowercase();
        let mult = match unit.as_str() {
            "" | "s" | "sec" | "secs" => 1,
            "m" | "min" | "mins" => 60,
            "h" | "hr" | "hrs" => 3600,
            "d" => 86_400,
            _ => {
                return Err(
                    "Cooldown must be seconds or a duration like 5m, 15m, or 1h.".into(),
                )
            }
        };
        num.checked_mul(mult)
            .ok_or_else(|| "Cooldown is too large.".to_string())?
    };
    if secs < MIN_TRIGGER_COOLDOWN_SECS {
        return Err(format!(
            "Cooldown must be at least {MIN_TRIGGER_COOLDOWN_SECS}s (1m)."
        ));
    }
    if secs > MAX_TRIGGER_COOLDOWN_SECS {
        return Err(format!(
            "Cooldown cannot exceed {MAX_TRIGGER_COOLDOWN_SECS}s (24h)."
        ));
    }
    Ok(secs)
}

/// Split a duration like `15m` / `900` / `1.5h` into numeric and unit parts.
/// Mirrors the TS regex `^(\d+(?:\.\d+)?)\s*(s|sec|secs|m|min|mins|h|hr|hrs|d)?$`.
fn split_number_unit(raw: &str) -> (&str, &str) {
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut seen_dot = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() {
            i += 1;
        } else if b == b'.' && !seen_dot {
            seen_dot = true;
            i += 1;
        } else {
            break;
        }
    }
    let (num, rest) = raw.split_at(i);
    (num, rest.trim())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotTriggerDraft {
    pub title: String,
    pub kind: BotTriggerKind,
    pub enabled: bool,
    pub project_path: String,
    pub glob_or_pattern: String,
    pub prompt_template: String,
    pub action: BotTriggerAction,
    pub cooldown: String,
}

impl Default for BotTriggerDraft {
    fn default() -> Self {
        let meta = BOT_TRIGGER_KINDS[0];
        Self {
            title: String::new(),
            kind: meta.kind,
            enabled: true,
            project_path: String::new(),
            glob_or_pattern: String::new(),
            prompt_template: String::new(),
            action: BotTriggerAction::RunAutomation,
            cooldown: DEFAULT_TRIGGER_COOLDOWN_SECS.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedTriggerDraft {
    pub title: String,
    pub kind: BotTriggerKind,
    pub enabled: bool,
    pub project_path: Option<String>,
    pub glob_or_pattern: Option<String>,
    pub prompt_template: String,
    pub action: BotTriggerAction,
    pub cooldown_secs: u64,
}

impl ValidatedTriggerDraft {
    pub fn to_create_input(&self, bot_id: &str) -> BotTriggerCreateInput {
        BotTriggerCreateInput {
            bot_id: bot_id.to_string(),
            title: self.title.clone(),
            kind: self.kind,
            enabled: Some(self.enabled),
            project_path: self.project_path.clone(),
            glob_or_pattern: self.glob_or_pattern.clone(),
            prompt_template: self.prompt_template.clone(),
            action: Some(self.action),
            cooldown_secs: Some(self.cooldown_secs),
        }
    }
}

pub fn validate_bot_trigger_draft(
    draft: &BotTriggerDraft,
) -> Result<ValidatedTriggerDraft, String> {
    let title = draft.title.trim();
    if title.is_empty() {
        return Err("Trigger title is required.".into());
    }
    if title.chars().count() > 120 {
        return Err("Trigger title must be 120 characters or fewer.".into());
    }
    let prompt_template = draft.prompt_template.trim();
    if prompt_template.is_empty() {
        return Err("Prompt template is required.".into());
    }
    if !BOT_TRIGGER_KINDS.iter().any(|k| k.kind == draft.kind) {
        return Err("Unsupported trigger kind.".into());
    }
    if !BOT_TRIGGER_ACTIONS.iter().any(|a| a.action == draft.action) {
        return Err("Unsupported trigger action.".into());
    }
    let cooldown_secs = parse_cooldown_input(&draft.cooldown, DEFAULT_TRIGGER_COOLDOWN_SECS)?;
    let project_path = trim_nonempty(&draft.project_path);
    let glob_or_pattern = trim_nonempty(&draft.glob_or_pattern);
    Ok(ValidatedTriggerDraft {
        title: title.to_string(),
        kind: draft.kind,
        enabled: draft.enabled,
        project_path,
        glob_or_pattern,
        prompt_template: prompt_template.to_string(),
        action: draft.action,
        cooldown_secs,
    })
}

fn trim_nonempty(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotTriggerFilter {
    pub bot_id: Option<String>,
    pub kind: Option<BotTriggerKind>,
    pub enabled_only: bool,
    pub query: String,
}

pub fn filter_bot_triggers(triggers: &[BotTrigger], options: &BotTriggerFilter) -> Vec<BotTrigger> {
    let q = options.query.trim().to_lowercase();
    let mut out: Vec<BotTrigger> = triggers
        .iter()
        .filter(|t| {
            if options.bot_id.as_deref().is_some_and(|id| t.bot_id != id) {
                return false;
            }
            if options.kind.is_some_and(|kind| t.kind != kind) {
                return false;
            }
            if options.enabled_only && !t.enabled {
                return false;
            }
            if !q.is_empty() {
                let haystack = format!(
                    "{}\n{}\n{}\n{}",
                    t.title,
                    t.prompt_template,
                    t.project_path.as_deref().unwrap_or(""),
                    t.glob_or_pattern.as_deref().unwrap_or("")
                )
                .to_lowercase();
                if !haystack.contains(&q) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        b.enabled
            .cmp(&a.enabled)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    out
}

pub fn is_trigger_in_cooldown(trigger: &BotTrigger, now_ms: u64) -> bool {
    let Some(last_fired) = trigger.last_fired_at else {
        return false;
    };
    now_ms.saturating_sub(last_fired) < trigger.cooldown_secs.saturating_mul(1000)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerStatusSummary {
    pub state: &'static str,
    pub label: String,
}

pub fn format_trigger_status_summary(trigger: &BotTrigger, now_ms: u64) -> TriggerStatusSummary {
    if !trigger.enabled {
        return TriggerStatusSummary {
            state: "disabled",
            label: "Paused".into(),
        };
    }
    if let Some(err) = trigger.last_error.as_deref().filter(|e| !e.trim().is_empty()) {
        return TriggerStatusSummary {
            state: "error",
            label: format!("Error: {err}"),
        };
    }
    if is_trigger_in_cooldown(trigger, now_ms) {
        if let Some(last_fired) = trigger.last_fired_at {
            let end = last_fired + trigger.cooldown_secs * 1000;
            let remaining_ms = end.saturating_sub(now_ms);
            let remaining_secs = remaining_ms.div_ceil(1000).max(1);
            return TriggerStatusSummary {
                state: "cooldown",
                label: format!(
                    "Cooldown ({} left)",
                    format_trigger_cooldown(remaining_secs)
                ),
            };
        }
    }
    if let Some(last_fired) = trigger.last_fired_at {
        return TriggerStatusSummary {
            state: "fired",
            label: format!(
                "Last fired {}",
                crate::model::items::format_relative_time(Some(last_fired), now_ms)
            ),
        };
    }
    if let Some(checked) = trigger.last_checked_at {
        return TriggerStatusSummary {
            state: "checked",
            label: format!(
                "Checked {}",
                crate::model::items::format_relative_time(Some(checked), now_ms)
            ),
        };
    }
    TriggerStatusSummary {
        state: "never",
        label: "Not checked yet".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_trigger(overrides: impl FnOnce(&mut BotTrigger)) -> BotTrigger {
        let mut t = BotTrigger {
            id: "trig_1".into(),
            bot_id: "bot_1".into(),
            title: "Watch unmerged worktrees".into(),
            kind: BotTriggerKind::UnmergedWorktree,
            enabled: true,
            project_path: None,
            glob_or_pattern: None,
            prompt_template: "Review unmerged branches.".into(),
            action: BotTriggerAction::RunAutomation,
            cooldown_secs: DEFAULT_TRIGGER_COOLDOWN_SECS,
            last_checked_at: None,
            last_fired_at: None,
            last_fingerprint: None,
            last_error: None,
            created_at: 1000,
            updated_at: 1000,
            extra: Default::default(),
        };
        overrides(&mut t);
        t
    }

    #[test]
    fn metadata_covers_four_kinds_and_two_actions() {
        assert_eq!(BOT_TRIGGER_KINDS.len(), 4);
        assert_eq!(BOT_TRIGGER_ACTIONS.len(), 2);
        assert_eq!(trigger_kind_meta(BotTriggerKind::CiFailure).short_label, "CI Fail");
        assert_eq!(
            trigger_action_meta(BotTriggerAction::CreateSuggestion).label,
            "Add to Up next"
        );
    }

    #[test]
    fn cooldown_format_and_parse_follow_bounds() {
        assert_eq!(format_trigger_cooldown(45), "45s");
        assert_eq!(format_trigger_cooldown(900), "15m");
        assert_eq!(format_trigger_cooldown(5400), "1h 30m");
        assert_eq!(format_trigger_cooldown(86_400), "1d");
        assert_eq!(parse_cooldown_input("15m", 900), Ok(900));
        assert_eq!(parse_cooldown_input("   ", 900), Ok(900));
        assert!(parse_cooldown_input("10s", 900).is_err());
        assert!(parse_cooldown_input("2d", 900).is_err());
        assert!(parse_cooldown_input("hourly", 900).is_err());
    }

    #[test]
    fn draft_validation_trims_fields_and_rejects_empty_required() {
        let draft = BotTriggerDraft {
            title: "  CI Failure Watch  ".into(),
            kind: BotTriggerKind::CiFailure,
            enabled: true,
            project_path: "  C:/Repo  ".into(),
            glob_or_pattern: "   ".into(),
            prompt_template: "  Diagnose the CI failure.  ".into(),
            action: BotTriggerAction::CreateSuggestion,
            cooldown: "30m".into(),
        };
        let validated = validate_bot_trigger_draft(&draft).unwrap();
        assert_eq!(validated.title, "CI Failure Watch");
        assert_eq!(validated.project_path.as_deref(), Some("C:/Repo"));
        assert_eq!(validated.glob_or_pattern, None);
        assert_eq!(validated.cooldown_secs, 1800);
        let input = validated.to_create_input("bot_x");
        assert_eq!(input.bot_id, "bot_x");
        assert_eq!(input.cooldown_secs, Some(1800));

        let mut empty_title = draft.clone();
        empty_title.title = "   ".into();
        assert!(validate_bot_trigger_draft(&empty_title).is_err());
        let mut empty_prompt = draft;
        empty_prompt.prompt_template = "   ".into();
        assert!(validate_bot_trigger_draft(&empty_prompt).is_err());
    }

    #[test]
    fn trigger_filter_sorts_enabled_then_updated_and_matches_query() {
        let list = vec![
            make_trigger(|t| {
                t.id = "t1".into();
                t.enabled = false;
                t.updated_at = 5000;
                t.title = "Paused one".into();
            }),
            make_trigger(|t| {
                t.id = "t2".into();
                t.updated_at = 2000;
                t.kind = BotTriggerKind::FileChange;
                t.glob_or_pattern = Some("*.rs".into());
                t.title = "Rust watch".into();
            }),
            make_trigger(|t| {
                t.id = "t3".into();
                t.updated_at = 3000;
                t.kind = BotTriggerKind::CiFailure;
                t.title = "CI watch".into();
            }),
            make_trigger(|t| {
                t.id = "t4".into();
                t.bot_id = "bot_2".into();
                t.updated_at = 9000;
            }),
        ];
        let filtered = filter_bot_triggers(
            &list,
            &BotTriggerFilter {
                bot_id: Some("bot_1".into()),
                ..Default::default()
            },
        );
        let ids: Vec<&str> = filtered.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["t3", "t2", "t1"]);
        let pattern = filter_bot_triggers(
            &list,
            &BotTriggerFilter {
                bot_id: Some("bot_1".into()),
                kind: Some(BotTriggerKind::FileChange),
                query: "*.rs".into(),
                enabled_only: false,
            },
        );
        assert_eq!(pattern.len(), 1);
        assert_eq!(pattern[0].id, "t2");
    }

    #[test]
    fn status_summary_reports_disabled_error_cooldown_fired_checked_never() {
        let now = 10_000_000;
        let in_cooldown = make_trigger(|t| {
            t.last_fired_at = Some(now - 300_000);
            t.cooldown_secs = 900;
        });
        assert!(is_trigger_in_cooldown(&in_cooldown, now));
        assert_eq!(format_trigger_status_summary(&in_cooldown, now).state, "cooldown");
        assert_eq!(
            format_trigger_status_summary(&make_trigger(|t| t.enabled = false), now).state,
            "disabled"
        );
        assert_eq!(
            format_trigger_status_summary(
                &make_trigger(|t| t.last_error = Some("gh not found".into())),
                now
            )
            .state,
            "error"
        );
        assert_eq!(
            format_trigger_status_summary(
                &make_trigger(|t| t.last_checked_at = Some(now - 120_000)),
                now
            )
            .state,
            "checked"
        );
        assert_eq!(
            format_trigger_status_summary(&make_trigger(|_| {}), now).state,
            "never"
        );
    }
}
