//! Item sorting, filtering, snooze parsing, and run/handoff labels.
//! Ported from `src/plugins/bots/model.ts`.

use mt_plugin_bots::types::{
    BotAutomation, BotAutomationRun, BotAutomationRunStatus, BotAutomationTrigger, BotHandoffRecord,
    BotItem, BotItemPriority, BotItemStatus, BotSessionRecord,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotItemFilter {
    All,
    NeedsYou,
    Open,
    Snoozed,
    Done,
}

impl BotItemFilter {
    pub const ALL: [BotItemFilter; 5] = [
        BotItemFilter::All,
        BotItemFilter::NeedsYou,
        BotItemFilter::Open,
        BotItemFilter::Snoozed,
        BotItemFilter::Done,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BotItemFilter::All => "All",
            BotItemFilter::NeedsYou => "Needs you",
            BotItemFilter::Open => "Open",
            BotItemFilter::Snoozed => "Snoozed",
            BotItemFilter::Done => "Done",
        }
    }
}

pub fn item_status_label(status: BotItemStatus) -> &'static str {
    match status {
        BotItemStatus::Planned => "Planned",
        BotItemStatus::Working => "In progress",
        BotItemStatus::Waiting => "Waiting",
        BotItemStatus::NeedsYou => "Needs you",
        BotItemStatus::Done => "Done",
        BotItemStatus::Canceled => "Canceled",
    }
}

pub fn item_priority_label(priority: BotItemPriority) -> &'static str {
    match priority {
        BotItemPriority::Low => "Low",
        BotItemPriority::Normal => "Normal",
        BotItemPriority::High => "High",
        BotItemPriority::Urgent => "Urgent",
    }
}

pub fn is_item_closed(status: BotItemStatus) -> bool {
    matches!(status, BotItemStatus::Done | BotItemStatus::Canceled)
}

pub fn can_snooze_item(item: &BotItem) -> bool {
    !is_item_closed(item.status)
}

pub fn parse_item_snooze_until_ms(item: &BotItem) -> Option<u64> {
    let raw = item.snoozed_until.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    crate::model::schedule::parse_once_timestamp(raw)
}

pub fn is_item_snoozed(item: &BotItem, now_ms: u64) -> bool {
    if is_item_closed(item.status) {
        return false;
    }
    parse_item_snooze_until_ms(item).is_some_and(|until| until > now_ms)
}

pub fn count_needs_you(items: &[BotItem], bot_id: Option<&str>, now_ms: u64) -> usize {
    items
        .iter()
        .filter(|item| {
            bot_id.is_none_or(|id| item.bot_id == id)
                && item.status == BotItemStatus::NeedsYou
                && !is_item_snoozed(item, now_ms)
        })
        .count()
}

pub fn count_open_items(items: &[BotItem], bot_id: Option<&str>, now_ms: u64) -> usize {
    items
        .iter()
        .filter(|item| {
            bot_id.is_none_or(|id| item.bot_id == id)
                && !is_item_closed(item.status)
                && !is_item_snoozed(item, now_ms)
        })
        .count()
}

pub fn count_snoozed_items(items: &[BotItem], bot_id: Option<&str>, now_ms: u64) -> usize {
    items
        .iter()
        .filter(|item| {
            bot_id.is_none_or(|id| item.bot_id == id) && is_item_snoozed(item, now_ms)
        })
        .count()
}

fn status_rank(status: BotItemStatus) -> u8 {
    match status {
        BotItemStatus::NeedsYou => 0,
        BotItemStatus::Working => 1,
        BotItemStatus::Waiting => 2,
        BotItemStatus::Planned => 3,
        BotItemStatus::Done => 4,
        BotItemStatus::Canceled => 5,
    }
}

fn priority_rank(priority: BotItemPriority) -> u8 {
    match priority {
        BotItemPriority::Urgent => 0,
        BotItemPriority::High => 1,
        BotItemPriority::Normal => 2,
        BotItemPriority::Low => 3,
    }
}

pub fn sort_bot_items(items: &[BotItem]) -> Vec<BotItem> {
    let mut out = items.to_vec();
    out.sort_by(|a, b| {
        status_rank(a.status)
            .cmp(&status_rank(b.status))
            .then_with(|| priority_rank(a.priority).cmp(&priority_rank(b.priority)))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn filter_bot_items(
    items: &[BotItem],
    bot_id: &str,
    filter: BotItemFilter,
    now_ms: u64,
) -> Vec<BotItem> {
    let filtered: Vec<BotItem> = items
        .iter()
        .filter(|item| {
            if item.bot_id != bot_id {
                return false;
            }
            match filter {
                BotItemFilter::All => true,
                BotItemFilter::NeedsYou => {
                    item.status == BotItemStatus::NeedsYou && !is_item_snoozed(item, now_ms)
                }
                BotItemFilter::Open => {
                    !is_item_closed(item.status) && !is_item_snoozed(item, now_ms)
                }
                BotItemFilter::Snoozed => is_item_snoozed(item, now_ms),
                BotItemFilter::Done => is_item_closed(item.status),
            }
        })
        .cloned()
        .collect();
    sort_bot_items(&filtered)
}

pub fn sort_bot_automations(automations: &[BotAutomation]) -> Vec<BotAutomation> {
    let mut out = automations.to_vec();
    out.sort_by(|a, b| {
        b.enabled
            .cmp(&a.enabled)
            .then_with(|| match (a.next_run_at, b.next_run_at) {
                (Some(an), Some(bn)) => an.cmp(&bn),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn runs_for_bot(runs: &[BotAutomationRun], bot_id: &str) -> Vec<BotAutomationRun> {
    let mut out: Vec<BotAutomationRun> = runs
        .iter()
        .filter(|run| run.bot_id == bot_id)
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn runs_for_automation(
    runs: &[BotAutomationRun],
    automation_id: &str,
) -> Vec<BotAutomationRun> {
    let mut out: Vec<BotAutomationRun> = runs
        .iter()
        .filter(|run| run.automation_id == automation_id)
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn sort_bot_sessions(sessions: &[BotSessionRecord]) -> Vec<BotSessionRecord> {
    let mut out = sessions.to_vec();
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn handoffs_for_bot(
    handoffs: &[BotHandoffRecord],
    bot_id: &str,
    direction: &str,
) -> Vec<BotHandoffRecord> {
    let mut out: Vec<BotHandoffRecord> = handoffs
        .iter()
        .filter(|h| match direction {
            "inbox" => h.to_bot_id == bot_id,
            "outbox" => h.from_bot_id == bot_id,
            _ => h.from_bot_id == bot_id || h.to_bot_id == bot_id,
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

pub fn run_automation_label(
    run: &BotAutomationRun,
    automation_titles: &std::collections::HashMap<String, String>,
    trigger_titles: &std::collections::HashMap<String, String>,
) -> String {
    if let Some(known) = automation_titles.get(&run.automation_id) {
        return known.clone();
    }
    let kind = run.kind.as_deref().unwrap_or("");
    if run.automation_id.starts_with("look_around:") || kind == "look_around" {
        return "Look around".to_string();
    }
    if run.automation_id.starts_with("trigger:") || kind == "trigger" {
        if let Some(trigger_id) = run.automation_id.strip_prefix("trigger:") {
            if let Some(title) = trigger_titles.get(trigger_id) {
                return format!("Trigger · {title}");
            }
        }
        return "Local trigger".to_string();
    }
    if kind == "tidy_up" {
        return "Memory tidy-up".to_string();
    }
    "Automation".to_string()
}

pub fn describe_run_status(status: BotAutomationRunStatus) -> &'static str {
    match status {
        BotAutomationRunStatus::Running => {
            "Running now — live progress is shown on the automation card above."
        }
        BotAutomationRunStatus::Completed => "Completed and reported back; its reply is below.",
        BotAutomationRunStatus::Quiet => {
            "Quiet run — the agent replied NO_REPLY, so there was nothing to report."
        }
        BotAutomationRunStatus::Failed => "The run failed; the error is below.",
        BotAutomationRunStatus::Skipped => "Skipped without running; the reason is below.",
    }
}

pub fn describe_run_trigger(trigger: BotAutomationTrigger) -> &'static str {
    match trigger {
        BotAutomationTrigger::Manual => "Run now",
        BotAutomationTrigger::Catchup => "Startup catch-up",
        BotAutomationTrigger::Schedule => "Schedule",
    }
}

pub fn run_status_label(status: BotAutomationRunStatus) -> &'static str {
    match status {
        BotAutomationRunStatus::Running => "Running",
        BotAutomationRunStatus::Completed => "Completed",
        BotAutomationRunStatus::Quiet => "Quiet",
        BotAutomationRunStatus::Failed => "Failed",
        BotAutomationRunStatus::Skipped => "Skipped",
    }
}

pub fn format_relative_time(ts_ms: Option<u64>, now_ms: u64) -> String {
    let Some(ts) = ts_ms else {
        return "Never".to_string();
    };
    if ts == 0 {
        return "Never".to_string();
    }
    if ts > now_ms {
        let diff = ts - now_ms;
        if diff < 5_000 {
            return "just now".to_string();
        }
        let secs = diff.div_ceil(1000);
        if secs < 60 {
            return format!("in {secs}s");
        }
        let mins = (secs + 30) / 60;
        if mins < 60 {
            return format!("in {mins}m");
        }
        let hours = (secs + 1800) / 3600;
        if hours < 24 {
            return format!("in {hours}h");
        }
        return format!("in {}d", (secs + 43_200) / 86_400);
    }
    let diff = now_ms - ts;
    let secs = diff / 1000;
    if secs < 10 {
        "just now".to_string()
    } else if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3_600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        let days = secs / 86_400;
        if days < 30 {
            format!("{days}d ago")
        } else {
            let (year, month, day) = mt_plugin_bots::cron::civil_from_days((ts / 1000 / 86_400) as i64);
            format!("{year:04}-{month:02}-{day:02}")
        }
    }
}

pub fn format_duration_ms(ms: u64) -> String {
    if ms == 0 {
        return "0ms".to_string();
    }
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let total_sec = (ms as f64 / 1000.0).round() as u64;
    if total_sec < 60 {
        let secs = ms as f64 / 1000.0;
        return if secs < 9.95 {
            format!("{secs:.1}s")
        } else {
            format!("{total_sec}s")
        };
    }
    if total_sec < 3600 {
        let mins = total_sec / 60;
        let secs = total_sec % 60;
        return if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        };
    }
    let total_min = (ms as f64 / 60_000.0).round() as u64;
    let hours = total_min / 60;
    let mins = total_min % 60;
    if mins == 0 {
        format!("{hours}h")
    } else {
        format!("{hours}h {mins}m")
    }
}

pub fn format_next_run(ts: Option<u64>, now_ms: u64) -> String {
    let Some(ts) = ts else {
        return "Not scheduled".to_string();
    };
    if ts <= now_ms {
        return "Due now".to_string();
    }
    let diff_ms = ts - now_ms;
    let sec = diff_ms.div_ceil(1000);
    if sec < 60 {
        return format!("in {sec}s");
    }
    let rounded_min = (sec as f64 / 60.0).round() as u64;
    if rounded_min < 60 {
        return format!("in {rounded_min}m");
    }
    if rounded_min < 24 * 60 {
        let hours = rounded_min / 60;
        let mins = rounded_min % 60;
        return if mins == 0 {
            format!("in {hours}h")
        } else {
            format!("in {hours}h {mins}m")
        };
    }
    format!("in {}d", ((sec as f64) / 86_400.0).round() as u64)
}

pub fn validate_bot_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Bot name is required.".into());
    }
    if trimmed.chars().count() > 60 {
        return Err("Bot name must be 60 characters or fewer.".into());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Bot name cannot contain control characters.".into());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Bot name cannot be \".\" or \"..\".".into());
    }
    Ok(trimmed.to_string())
}

pub fn validate_memory_note_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Memory note name is required.".into());
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
        return Err("Memory note name cannot contain path separators or \"..\".".into());
    }
    let stem = if trimmed.to_ascii_lowercase().ends_with(".md") {
        &trimmed[..trimmed.len() - 3]
    } else {
        trimmed
    };
    if stem.is_empty() {
        return Err("Memory note name cannot be empty.".into());
    }
    if stem.chars().count() > 80 {
        return Err("Memory note name must be 80 characters or fewer.".into());
    }
    let mut chars = stem.chars();
    let Some(first) = chars.next() else {
        return Err("Memory note name cannot be empty.".into());
    };
    if !first.is_ascii_alphanumeric()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(
            "Memory note name must start with a letter or digit and use only letters, digits, \".\", \"_\", or \"-\"."
                .into(),
        );
    }
    let base = stem.split('.').next().unwrap_or(stem).to_ascii_uppercase();
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&base.as_str()) {
        return Err(format!("\"{stem}\" is a reserved Windows filename."));
    }
    Ok(format!("{stem}.md"))
}

pub fn linked_prs_for_item(item: &BotItem) -> Vec<String> {
    item.links
        .iter()
        .filter(|link| {
            matches!(
                link.kind,
                mt_plugin_bots::types::BotItemLinkKind::PullRequest
            )
        })
        .map(|link| link.r#ref.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, bot_id: &str, status: BotItemStatus, priority: BotItemPriority, updated: u64) -> BotItem {
        BotItem {
            id: id.into(),
            bot_id: bot_id.into(),
            session_id: None,
            title: format!("Item {id}"),
            description: String::new(),
            status,
            priority,
            question: None,
            owner_answer: None,
            answer_delivery: None,
            artifacts: vec![],
            updates: vec![],
            created_at: updated,
            updated_at: updated,
            resolved_at: None,
            source_bot_id: None,
            source_bot_name: None,
            wait_kind: None,
            wait_reason: None,
            resume_at: None,
            links: vec![],
            kind: Default::default(),
            snoozed_until: None,
            waiting_check_back_at: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn counts_ignore_closed_and_snoozed_items() {
        let now = 1_000_000;
        let mut snoozed = item("s", "a", BotItemStatus::NeedsYou, BotItemPriority::High, 100);
        snoozed.snoozed_until = Some("1970-01-01T00:20:00Z".to_string()); // 1_200_000ms
        let items = vec![
            item("n", "a", BotItemStatus::NeedsYou, BotItemPriority::Normal, 100),
            snoozed,
            item("d", "a", BotItemStatus::Done, BotItemPriority::Urgent, 100),
            item("w", "b", BotItemStatus::Working, BotItemPriority::Low, 100),
        ];
        assert_eq!(count_needs_you(&items, None, now), 1);
        assert_eq!(count_needs_you(&items, Some("a"), now), 1);
        assert_eq!(count_open_items(&items, Some("a"), now), 1);
        assert_eq!(count_open_items(&items, None, now), 2);
        assert_eq!(count_snoozed_items(&items, Some("a"), now), 1);
    }

    #[test]
    fn sort_and_filter_items_follow_status_priority_and_time() {
        let items = vec![
            item("c", "a", BotItemStatus::Working, BotItemPriority::Normal, 100),
            item("a", "a", BotItemStatus::Working, BotItemPriority::Normal, 100),
            item("b", "a", BotItemStatus::Working, BotItemPriority::Normal, 200),
            item("hi", "a", BotItemStatus::Working, BotItemPriority::High, 10),
            item("urg", "a", BotItemStatus::Working, BotItemPriority::Urgent, 1),
            item("done", "a", BotItemStatus::Done, BotItemPriority::Urgent, 999),
            item("ask", "a", BotItemStatus::NeedsYou, BotItemPriority::Low, 1),
            item("wait", "a", BotItemStatus::Waiting, BotItemPriority::Urgent, 500),
            item("plan", "a", BotItemStatus::Planned, BotItemPriority::Urgent, 500),
        ];
        let sorted = sort_bot_items(&items);
        let ids: Vec<&str> = sorted.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["ask", "urg", "hi", "b", "a", "c", "wait", "plan", "done"]);
        let open_list = filter_bot_items(&items, "a", BotItemFilter::Open, 1000);
        let open: Vec<&str> = open_list.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(open, vec!["ask", "urg", "hi", "b", "a", "c", "wait", "plan"]);
        let done_list = filter_bot_items(&items, "a", BotItemFilter::Done, 1000);
        let done: Vec<&str> = done_list.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(done, vec!["done"]);
    }

    #[test]
    fn bot_name_and_memory_note_validation_match_rules() {
        assert_eq!(validate_bot_name("  Reviewer  "), Ok("Reviewer".into()));
        assert!(validate_bot_name("  ").is_err());
        assert!(validate_bot_name(".").is_err());
        assert!(validate_bot_name(&"a".repeat(61)).is_err());
        assert_eq!(validate_memory_note_name("2026-01-01").unwrap(), "2026-01-01.md");
        assert_eq!(validate_memory_note_name("Notes.MD").unwrap(), "Notes.md");
        assert!(validate_memory_note_name("../x").is_err());
        assert!(validate_memory_note_name("CON").is_err());
        assert!(validate_memory_note_name("con-helper").is_ok());
    }

    #[test]
    fn relative_time_and_duration_formatting() {
        assert_eq!(format_relative_time(None, 1000), "Never");
        assert_eq!(format_relative_time(Some(0), 1000), "Never");
        assert_eq!(format_relative_time(Some(995_000), 1_000_000), "just now");
        assert_eq!(format_relative_time(Some(940_000), 1_000_000), "1m ago");
        assert_eq!(format_relative_time(Some(1_004_000), 1_000_000), "just now");
        assert_eq!(format_duration_ms(0), "0ms");
        assert_eq!(format_duration_ms(450), "450ms");
        assert_eq!(format_duration_ms(1500), "1.5s");
        assert_eq!(format_duration_ms(135_000), "2m 15s");
        assert_eq!(format_next_run(None, 0), "Not scheduled");
        assert_eq!(format_next_run(Some(100), 200), "Due now");
        assert_eq!(format_next_run(Some(2000), 1000), "in 1s");
    }

    #[test]
    fn run_labels_explain_lookaround_trigger_and_tidyup() {
        let mut titles = std::collections::HashMap::new();
        titles.insert("a1".to_string(), "Nightly".to_string());
        let mut triggers = std::collections::HashMap::new();
        triggers.insert("trig_1".to_string(), "Watch files".to_string());
        let mut run = BotAutomationRun {
            id: "r".into(),
            automation_id: "a1".into(),
            bot_id: "b".into(),
            trigger: BotAutomationTrigger::Schedule,
            status: BotAutomationRunStatus::Completed,
            started_at: 0,
            finished_at: None,
            duration_ms: 0,
            summary: None,
            error: None,
            session_id: None,
            item_id: None,
            attempts: 1,
            retried_reason: None,
            activity: vec![],
            has_transcript: false,
            kind: None,
            extra: Default::default(),
        };
        assert_eq!(run_automation_label(&run, &titles, &triggers), "Nightly");
        run.automation_id = "trigger:trig_1".into();
        assert_eq!(run_automation_label(&run, &titles, &triggers), "Trigger · Watch files");
        run.automation_id = "trigger:gone".into();
        assert_eq!(run_automation_label(&run, &titles, &triggers), "Local trigger");
        run.automation_id = "look_around:x".into();
        assert_eq!(run_automation_label(&run, &titles, &triggers), "Look around");
        run.kind = Some("tidy_up".into());
        run.automation_id = "other".into();
        assert_eq!(run_automation_label(&run, &titles, &triggers), "Memory tidy-up");
        assert!(describe_run_status(BotAutomationRunStatus::Quiet).contains("NO_REPLY"));
        assert_eq!(describe_run_trigger(BotAutomationTrigger::Manual), "Run now");
    }
}
