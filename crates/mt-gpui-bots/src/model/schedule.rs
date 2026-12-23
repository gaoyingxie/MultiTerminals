//! Schedule validation and human-readable labels ported from `model.ts`.

use mt_plugin_bots::types::BotScheduleKind;

use crate::forms::AutomationDraft;

const MIN_INTERVAL_SECS: u64 = 15;
const MAX_INTERVAL_SECS: u64 = 365 * 86_400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulePreview {
    /// Pristine form: nothing has been edited or submitted yet, so stay quiet.
    Idle,
    Valid(String),
    Invalid(String),
}

impl AutomationDraft {
    pub fn mark_schedule_touched(&mut self) {
        self.schedule_touched = true;
    }

    /// Validation error the form should surface. Pristine forms stay quiet
    /// until the schedule is edited or creation/checking is attempted.
    pub fn schedule_error(&self) -> Option<String> {
        if !self.schedule_touched {
            return None;
        }
        self.next_run_preview(mt_plugin_bots::now_ms()).err()
    }

    pub fn schedule_preview(&self, now_ms: u64) -> SchedulePreview {
        match self.next_run_preview(now_ms) {
            Ok(text) => SchedulePreview::Valid(text),
            Err(err) if self.schedule_touched => SchedulePreview::Invalid(err),
            Err(_) => SchedulePreview::Idle,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulePreset {
    pub id: &'static str,
    pub label: &'static str,
    pub kind: BotScheduleKind,
    pub expr: &'static str,
}

pub const BOT_SCHEDULE_PRESETS: [SchedulePreset; 5] = [
    SchedulePreset {
        id: "every-30m",
        label: "Every 30 minutes",
        kind: BotScheduleKind::Interval,
        expr: "30m",
    },
    SchedulePreset {
        id: "every-2h",
        label: "Every 2 hours",
        kind: BotScheduleKind::Interval,
        expr: "2h",
    },
    SchedulePreset {
        id: "daily-9am",
        label: "Daily at 09:00",
        kind: BotScheduleKind::Cron,
        expr: "0 9 * * *",
    },
    SchedulePreset {
        id: "weekdays-9am",
        label: "Weekdays at 09:00",
        kind: BotScheduleKind::Cron,
        expr: "0 9 * * 1-5",
    },
    SchedulePreset {
        id: "monday-9am",
        label: "Mondays at 09:00",
        kind: BotScheduleKind::Cron,
        expr: "0 9 * * 1",
    },
];

fn parse_interval(raw: &str) -> Option<(u64, char)> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    let (digits, unit) = trimmed.split_at(trimmed.len().saturating_sub(1));
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let unit = unit.chars().next()?;
    if !matches!(unit, 's' | 'm' | 'h' | 'd') {
        return None;
    }
    let value: u64 = digits.parse().ok()?;
    let secs = match unit {
        's' => value,
        'm' => value.checked_mul(60)?,
        'h' => value.checked_mul(3600)?,
        'd' => value.checked_mul(86_400)?,
        _ => return None,
    };
    Some((secs, unit))
}

fn validate_cron_field(value: &str, min: u32, max: u32, label: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err(format!("Cron {label} field is empty."));
    }
    for part in value.split(',') {
        if part.is_empty() {
            return Err(format!("Invalid empty list item in cron {label} field."));
        }
        let mut pieces = part.split('/');
        let base = pieces.next().unwrap_or("");
        let step = pieces.next();
        if pieces.next().is_some() {
            return Err(format!("Invalid step syntax in cron {label} field."));
        }
        if let Some(step_raw) = step {
            let step: u32 = step_raw
                .parse()
                .map_err(|_| format!("Invalid step \"{step_raw}\" in cron {label} field."))?;
            if step == 0 {
                return Err(format!("Step cannot be 0 in cron {label} field."));
            }
        }
        if base == "*" {
            continue;
        }
        let range: Vec<&str> = base.split('-').collect();
        match range.as_slice() {
            [one] => {
                parse_cron_number(one, min, max, label)?;
            }
            [start, end] => {
                let a = parse_cron_number(start, min, max, label)?;
                let b = parse_cron_number(end, min, max, label)?;
                if a > b {
                    return Err(format!("Cron {label} range {start}-{end} is reversed."));
                }
            }
            _ => return Err(format!("Invalid range in cron {label} field.")),
        }
    }
    Ok(())
}

fn parse_cron_number(raw: &str, min: u32, max: u32, label: &str) -> Result<u32, String> {
    let n: u32 = raw
        .parse()
        .map_err(|_| format!("Invalid number \"{raw}\" in cron {label} field."))?;
    if n < min || n > max {
        return Err(format!("Value {n} out of bounds ({min}-{max}) in cron {label} field."));
    }
    Ok(n)
}

/// Parse a one-shot timestamp accepting epoch ms, ISO-8601 with `T` or space
/// separator, and date-only `YYYY-MM-DD` (midnight UTC).
pub fn parse_once_timestamp(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<u64>().ok().filter(|ms| *ms > 0);
    }
    let normalized = if trimmed.len() == 10
        && trimmed.as_bytes()[4] == b'-'
        && trimmed.as_bytes()[7] == b'-'
        && !trimmed.contains(['T', 't'])
    {
        format!("{trimmed}T00:00:00Z")
    } else if let Some((date, time)) = trimmed.split_once(' ') {
        format!("{date}T{time}")
    } else {
        trimmed.to_string()
    };
    mt_plugin_bots::cron::parse_once_ms(&normalized, 0).ok()
}
pub fn validate_schedule_input(kind: BotScheduleKind, expr: &str) -> Result<(), String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("Schedule expression is required.".into());
    }
    match kind {
        BotScheduleKind::Interval => {
            let Some((secs, _)) = parse_interval(trimmed) else {
                return Err(
                    "Interval must be a positive integer with unit s, m, h, or d (e.g. 30m, 2h)."
                        .into(),
                );
            };
            if secs < MIN_INTERVAL_SECS {
                return Err(format!("Interval must be at least {MIN_INTERVAL_SECS}s."));
            }
            if secs > MAX_INTERVAL_SECS {
                return Err("Interval cannot exceed 365 days.".into());
            }
            Ok(())
        }
        BotScheduleKind::Once => {
            if parse_once_timestamp(trimmed).is_some() {
                Ok(())
            } else {
                Err(
                    "One-time schedule must be an ISO-8601 date/time or epoch milliseconds."
                        .into(),
                )
            }
        }
        BotScheduleKind::Cron => {
            let fields: Vec<&str> = trimmed.split_whitespace().collect();
            if fields.len() != 5 {
                return Err(
                    "Cron expression must have exactly 5 fields: minute hour day month weekday."
                        .into(),
                );
            }
            let specs: [(&str, u32, u32, &str); 5] = [
                (fields[0], 0, 59, "minute"),
                (fields[1], 0, 23, "hour"),
                (fields[2], 1, 31, "day-of-month"),
                (fields[3], 1, 12, "month"),
                (fields[4], 0, 7, "weekday"),
            ];
            for (value, min, max, label) in specs {
                validate_cron_field(value, min, max, label)?;
            }
            Ok(())
        }
    }
}

fn pad2(n: u32) -> String {
    format!("{n:02}")
}

pub fn format_schedule_label(kind: BotScheduleKind, expr: &str) -> String {
    let trimmed = expr.trim();
    match kind {
        BotScheduleKind::Interval => {
            let Some((secs, unit)) = parse_interval(trimmed) else {
                return if trimmed.is_empty() {
                    "Invalid interval".to_string()
                } else {
                    format!("Every {trimmed}")
                };
            };
            let value = match unit {
                's' => secs,
                'm' => secs / 60,
                'h' => secs / 3600,
                'd' => secs / 86_400,
                _ => secs,
            };
            let (singular, plural) = match unit {
                's' => ("second", "seconds"),
                'm' => ("minute", "minutes"),
                'h' => ("hour", "hours"),
                _ => ("day", "days"),
            };
            if value == 1 {
                format!("Every {singular}")
            } else {
                format!("Every {value} {plural}")
            }
        }
        BotScheduleKind::Once => {
            let trimmed = trimmed.trim();
            if trimmed.is_empty() {
                return "One-time".to_string();
            }
            let ms = parse_once_timestamp(trimmed);
            let Some(ms) = ms else {
                return format!("Once: {trimmed}");
            };
            let total_secs = (ms / 1000) as i64;
            let days = total_secs.div_euclid(86_400);
            let rem = total_secs.rem_euclid(86_400);
            let (year, month, day) = mt_plugin_bots::cron::civil_from_days(days);
            format!(
                "Once: {year:04}-{month:02}-{day:02} {:02}:{:02}",
                rem / 3600,
                (rem % 3600) / 60
            )
        }
        BotScheduleKind::Cron => {
            let fields: Vec<&str> = trimmed.split_whitespace().collect();
            if fields.len() != 5 {
                return if trimmed.is_empty() {
                    "Invalid cron".to_string()
                } else {
                    format!("Cron: {trimmed}")
                };
            }
            let (min, hour, dom, month, dow) = (fields[0], fields[1], fields[2], fields[3], fields[4]);
            if min == "*" && hour == "*" && dom == "*" && month == "*" && dow == "*" {
                return "Every minute".to_string();
            }
            if hour == "*" && dom == "*" && month == "*" && dow == "*" {
                if let Some(n) = min.strip_prefix("*/").and_then(|s| s.parse::<u32>().ok()) {
                    return if n == 1 {
                        "Every minute".to_string()
                    } else {
                        format!("Every {n} minutes")
                    };
                }
            }
            if let Some(n) = hour
                .strip_prefix("*/")
                .and_then(|s| s.parse::<u32>().ok())
            {
                if min == "0" && dom == "*" && month == "*" && dow == "*" {
                    return if n == 1 {
                        "Hourly".to_string()
                    } else {
                        format!("Every {n} hours")
                    };
                }
            }
            if let Ok(m) = min.parse::<u32>() {
                if hour == "*" && dom == "*" && month == "*" && dow == "*" {
                    return if m == 0 {
                        "Hourly".to_string()
                    } else {
                        format!("Hourly at :{:02}", m)
                    };
                }
                if let Ok(h) = hour.parse::<u32>() {
                    if month == "*" {
                        let hhmm = format!("{:02}:{:02}", h, m);
                        if dom == "*" && dow == "*" {
                            return format!("Daily at {hhmm}");
                        }
                        if dom == "*" && dow == "1-5" {
                            return format!("Weekdays at {hhmm}");
                        }
                        if dom == "*" && matches!(dow, "0,6" | "6,0" | "6,7" | "7,6") {
                            return format!("Weekends at {hhmm}");
                        }
                        if dom == "*" && dow.len() == 1 && dow.chars().all(|c| ('0'..='7').contains(&c))
                        {
                            let day_idx = dow.parse::<u32>().unwrap_or(0) % 7;
                            const DAY_NAMES: [&str; 7] = [
                                "Sunday",
                                "Monday",
                                "Tuesday",
                                "Wednesday",
                                "Thursday",
                                "Friday",
                                "Saturday",
                            ];
                            return format!("{}s at {hhmm}", DAY_NAMES[day_idx as usize]);
                        }
                        if dow == "*" && dom.chars().all(|c| c.is_ascii_digit()) {
                            if let Ok(day) = dom.parse::<u32>() {
                                return format!("Monthly on day {day} at {hhmm}");
                            }
                        }
                    }
                }
            }
            format!("Cron: {}", fields.join(" "))
        }
    }
}

pub fn format_snooze_until_label(snoozed_until: Option<&str>, now_ms: u64) -> Option<String> {
    let raw = snoozed_until?.trim();
    if raw.is_empty() {
        return None;
    }
    let ms = crate::model::schedule::parse_once_timestamp(raw)?;
    if ms <= now_ms {
        return None;
    }
    let total_secs = (ms / 1000) as i64;
    let days = total_secs.div_euclid(86_400);
    let rem = total_secs.rem_euclid(86_400);
    let (year, month, day) = mt_plugin_bots::cron::civil_from_days(days);
    let _ = pad2(0);
    Some(format!(
        "Snoozed until {year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_validate_and_format_exactly_as_labelled() {
        for preset in &BOT_SCHEDULE_PRESETS {
            assert_eq!(validate_schedule_input(preset.kind, preset.expr), Ok(()));
            assert_eq!(format_schedule_label(preset.kind, preset.expr), preset.label);
        }
    }

    #[test]
    fn intervals_validate_bounds_and_reject_bad_units() {
        for expr in ["15s", "45s", "1m", "30m", "2h", "1d", "365d", " 10M "] {
            assert!(validate_schedule_input(BotScheduleKind::Interval, expr).is_ok(), "{expr}");
        }
        for expr in ["", "   ", "0m", "0s", "10s", "-5m", "1.5h", "30", "30ms", "30 m", "366d", "abc"] {
            assert!(validate_schedule_input(BotScheduleKind::Interval, expr).is_err(), "{expr}");
        }
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, "1s"), "Every second");
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, "30s"), "Every 30 seconds");
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, "1m"), "Every minute");
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, "30m"), "Every 30 minutes");
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, "1h"), "Every hour");
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, "2h"), "Every 2 hours");
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, "1d"), "Every day");
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, "3d"), "Every 3 days");
        assert_eq!(format_schedule_label(BotScheduleKind::Interval, ""), "Invalid interval");
    }

    #[test]
    fn once_schedules_accept_iso_and_epoch_and_reject_bad_dates() {
        for expr in [
            "2026-11-26T09:30:00Z",
            "2026-11-26T09:30:00+08:00",
            "2026-11-26 09:30",
            "2026-11-26",
            "2026-11-26T09:30:00.123456Z",
            "1795600000000",
        ] {
            assert!(validate_schedule_input(BotScheduleKind::Once, expr).is_ok(), "{expr}");
        }
        for expr in [
            "",
            "0",
            "tomorrow",
            "2026-02-30T10:00:00Z",
            "2026-13-01T10:00:00Z",
            "2026-05-01T25:00:00Z",
            "2026-05-01T10:60:00Z",
        ] {
            assert!(validate_schedule_input(BotScheduleKind::Once, expr).is_err(), "{expr}");
        }
        assert_eq!(
            format_schedule_label(BotScheduleKind::Once, "2026-11-26T09:30:00Z"),
            "Once: 2026-11-26 09:30"
        );
        assert_eq!(format_schedule_label(BotScheduleKind::Once, ""), "One-time");
        assert_eq!(format_schedule_label(BotScheduleKind::Once, "bad"), "Once: bad");
    }

    #[test]
    fn cron_fields_validate_ranges_steps_lists_and_syntax() {
        for expr in [
            "* * * * *",
            "0 9 * * *",
            "*/15 9-17 * * 1-5",
            "0,30 8,20 1-15 */2 0,7",
            "5/10 0 31 12 0-6",
        ] {
            assert!(validate_schedule_input(BotScheduleKind::Cron, expr).is_ok(), "{expr}");
        }
        for expr in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 0 *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "10-5 * * * *",
            "1,,2 * * * *",
            "1/2/3 * * * *",
            "MON * * * *",
        ] {
            assert!(validate_schedule_input(BotScheduleKind::Cron, expr).is_err(), "{expr}");
        }
    }

    #[test]
    fn cron_labels_cover_common_shapes_and_fallbacks() {
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "* * * * *"), "Every minute");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "*/1 * * * *"), "Every minute");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "*/15 * * * *"), "Every 15 minutes");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "0 * * * *"), "Hourly");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "15 * * * *"), "Hourly at :15");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "0 */3 * * *"), "Every 3 hours");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "0 9 * * *"), "Daily at 09:00");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "30 8 * * 1-5"), "Weekdays at 08:30");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "0 10 * * 0,6"), "Weekends at 10:00");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "0 9 * * 1"), "Mondays at 09:00");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "0 9 * * 7"), "Sundays at 09:00");
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, "0 9 1 * *"), "Monthly on day 1 at 09:00");
        assert_eq!(
            format_schedule_label(BotScheduleKind::Cron, "0 9,18 * * 1,3,5"),
            "Cron: 0 9,18 * * 1,3,5"
        );
        assert_eq!(format_schedule_label(BotScheduleKind::Cron, ""), "Invalid cron");
    }

    #[test]
    fn snooze_labels_only_show_future_deadlines() {
        assert_eq!(format_snooze_until_label(None, 0), None);
        assert_eq!(
            format_snooze_until_label(Some("2026-11-26T10:30:00Z"), 1_000),
            Some("Snoozed until 2026-11-26 10:30".to_string())
        );
        assert_eq!(
            format_snooze_until_label(Some("2020-01-01T00:00:00Z"), 1_600_000_000_000),
            None
        );
    }
}
