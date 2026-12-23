//! Pure-Rust schedule parser and next-run calculator (`cron`, `interval`, `once`).

use super::types::BotScheduleKind;

const MS_PER_MINUTE: u64 = 60_000;
const MS_PER_HOUR: u64 = 60 * MS_PER_MINUTE;
const MS_PER_DAY: u64 = 24 * MS_PER_HOUR;
const MAX_INTERVAL_MS: u64 = 30 * MS_PER_DAY;
const MAX_CRON_SEARCH_DAYS: i64 = 366;

#[cfg(windows)]
pub fn local_offset_secs_at(utc_ms: u64) -> i64 {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
    let utc = system_time_of(utc_ms);
    let mut local = SYSTEMTIME::default();
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) };
    if ok == 0 { return 0; }
    system_time_secs(&local) - (utc_ms / 1_000) as i64
}

#[cfg(not(windows))]
pub fn local_offset_secs_at(_utc_ms: u64) -> i64 { 0 }

pub fn local_offset_secs() -> i64 { local_offset_secs_at(super::now_ms()) }

#[cfg(windows)]
fn system_time_of(utc_ms: u64) -> windows_sys::Win32::Foundation::SYSTEMTIME {
    let secs = (utc_ms / 1_000) as i64;
    let (days, sec_of_day) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    windows_sys::Win32::Foundation::SYSTEMTIME {
        wYear: year as u16, wMonth: month as u16, wDayOfWeek: dow_from_days(days) as u16,
        wDay: day as u16, wHour: (sec_of_day / 3_600) as u16,
        wMinute: ((sec_of_day % 3_600) / 60) as u16, wSecond: (sec_of_day % 60) as u16,
        wMilliseconds: (utc_ms % 1_000) as u16,
    }
}

#[cfg(windows)]
fn system_time_secs(t: &windows_sys::Win32::Foundation::SYSTEMTIME) -> i64 {
    days_from_civil(t.wYear as i64, t.wMonth as u32, t.wDay as u32) * 86_400
        + t.wHour as i64 * 3_600 + t.wMinute as i64 * 60 + t.wSecond as i64
}

pub fn compute_next_run(kind: &BotScheduleKind, expr: &str, after_ms: u64) -> Result<Option<u64>, String> {
    let offset = local_offset_secs_at(after_ms);
    let next = compute_next_run_with_offset(kind, expr, after_ms, offset)?;
    match next {
        Some(c) if local_offset_secs_at(c) != offset => {
            compute_next_run_with_offset(kind, expr, after_ms, local_offset_secs_at(c))
        }
        _ => Ok(next),
    }
}

pub fn compute_next_run_with_offset(
    kind: &BotScheduleKind,
    expr: &str,
    after_ms: u64,
    tz_offset_secs: i64,
) -> Result<Option<u64>, String> {
    match kind {
        BotScheduleKind::Cron => Ok(CronExpr::parse(expr)?.next_after(after_ms, tz_offset_secs)),
        BotScheduleKind::Interval => Ok(Some(after_ms.saturating_add(parse_interval_ms(expr)?))),
        BotScheduleKind::Once => {
            let target = parse_once_ms(expr, tz_offset_secs)?;
            Ok((target > after_ms).then_some(target))
        }
    }
}

#[allow(dead_code)]
pub fn validate_schedule(kind: &BotScheduleKind, expr: &str) -> Result<(), String> {
    match kind {
        BotScheduleKind::Cron => { CronExpr::parse(expr)?; Ok(()) }
        BotScheduleKind::Interval => { parse_interval_ms(expr)?; Ok(()) }
        BotScheduleKind::Once => { parse_once_ms(expr, local_offset_secs())?; Ok(()) }
    }
}

pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let (m, d) = (month as u64, day as u64);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

pub fn dow_from_days(days: i64) -> u32 { (days + 4).rem_euclid(7) as u32 }

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 { 29 } else { 28 },
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy)]
struct FieldSet { bits: u64, wildcard: bool }

impl FieldSet {
    fn contains(self, value: u32) -> bool { value < 64 && ((self.bits >> value) & 1) != 0 }
}

#[derive(Debug, Clone)]
struct CronExpr {
    minutes: FieldSet, hours: FieldSet, doms: FieldSet, months: FieldSet, dows: FieldSet,
}

impl CronExpr {
    fn parse(expr: &str) -> Result<Self, String> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(format!("cron expression must have 5 fields (min hour dom month dow), got {}", fields.len()));
        }
        Ok(Self {
            minutes: parse_field(fields[0], 0, 59, false, "minute")?,
            hours: parse_field(fields[1], 0, 23, false, "hour")?,
            doms: parse_field(fields[2], 1, 31, false, "day-of-month")?,
            months: parse_field(fields[3], 1, 12, false, "month")?,
            dows: parse_field(fields[4], 0, 7, true, "day-of-week")?,
        })
    }

    fn next_after(&self, after_ms: u64, tz_offset_secs: i64) -> Option<u64> {
        let mut utc_secs = ((after_ms / MS_PER_MINUTE) + 1) as i64 * 60;
        let max_utc_secs = utc_secs + MAX_CRON_SEARCH_DAYS * 86_400;
        while utc_secs <= max_utc_secs {
            let local_secs = utc_secs + tz_offset_secs;
            let (days, sec_of_day) = (local_secs.div_euclid(86_400), local_secs.rem_euclid(86_400));
            let (year, month, day) = civil_from_days(days);
            if !self.months.contains(month) {
                let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
                utc_secs = days_from_civil(ny, nm, 1) * 86_400 - tz_offset_secs;
                continue;
            }
            let dow = dow_from_days(days);
            let day_ok = match (self.doms.wildcard, self.dows.wildcard) {
                (true, true) => true,
                (true, false) => self.dows.contains(dow),
                (false, true) => self.doms.contains(day),
                (false, false) => self.doms.contains(day) || self.dows.contains(dow),
            };
            if !day_ok {
                utc_secs = (days + 1) * 86_400 - tz_offset_secs;
                continue;
            }
            let hour = (sec_of_day / 3_600) as u32;
            if !self.hours.contains(hour) {
                utc_secs = days * 86_400 + (hour as i64 + 1) * 3_600 - tz_offset_secs;
                continue;
            }
            let minute = ((sec_of_day % 3_600) / 60) as u32;
            if !self.minutes.contains(minute) {
                utc_secs += 60;
                continue;
            }
            if utc_secs >= 0 { return Some((utc_secs as u64) * 1_000); }
            utc_secs += 60;
        }
        None
    }
}

fn parse_field(raw: &str, min: u32, max: u32, wrap_sunday: bool, label: &str) -> Result<FieldSet, String> {
    if raw.is_empty() { return Err(format!("empty cron {label} field")); }
    let (wildcard, mut bits) = (raw == "*", 0u64);
    for part in raw.split(',') {
        if part.is_empty() { return Err(format!("invalid empty list item in cron {label} field '{raw}'")); }
        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let s: u32 = rhs.parse().map_err(|_| format!("invalid step '{rhs}' in cron {label} field"))?;
                if s == 0 { return Err(format!("step cannot be 0 in cron {label} field '{raw}'")); }
                (lhs, Some(s))
            }
            None => (part, None),
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let (s, e) = (parse_bound(a, min, max, label)?, parse_bound(b, min, max, label)?);
            if s > e { return Err(format!("range start {s} > end {e} in cron {label} field '{raw}'")); }
            (s, e)
        } else {
            let v = parse_bound(range_part, min, max, label)?;
            if step.is_some() { (v, max) } else { (v, v) }
        };
        let (step_val, mut cur) = (step.unwrap_or(1), start);
        while cur <= end {
            bits |= 1u64 << (if wrap_sunday && cur == 7 { 0 } else { cur });
            match cur.checked_add(step_val) { Some(n) => cur = n, None => break }
        }
    }
    if bits == 0 { return Err(format!("cron {label} field '{raw}' matched no values")); }
    Ok(FieldSet { bits, wildcard })
}

fn parse_bound(raw: &str, min: u32, max: u32, label: &str) -> Result<u32, String> {
    let val: u32 = raw.parse().map_err(|_| format!("invalid integer '{raw}' in cron {label} field"))?;
    if val < min || val > max {
        return Err(format!("value {val} out of range {min}..={max} in cron {label} field"));
    }
    Ok(val)
}

pub fn parse_interval_ms(expr: &str) -> Result<u64, String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() { return Err("interval expression cannot be empty".into()); }
    let lower = trimmed.to_ascii_lowercase();
    let (num_str, unit_ms) = if let Some(n) = lower.strip_suffix('m') { (n, MS_PER_MINUTE) }
        else if let Some(n) = lower.strip_suffix('h') { (n, MS_PER_HOUR) }
        else if let Some(n) = lower.strip_suffix('d') { (n, MS_PER_DAY) }
        else if lower.bytes().all(|b| b.is_ascii_digit()) { (lower.as_str(), MS_PER_MINUTE) }
        else { return Err(format!("invalid interval '{expr}': expected <N>m, <N>h, <N>d, or integer minutes")); };
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid interval number in '{expr}'"));
    }
    let count: u64 = num_str.parse().map_err(|_| format!("interval value overflow in '{expr}'"))?;
    if count == 0 { return Err("interval must be at least 1 minute".into()); }
    let duration_ms = count.checked_mul(unit_ms).ok_or_else(|| format!("interval overflow in '{expr}'"))?;
    if duration_ms < MS_PER_MINUTE { return Err("interval must be at least 1 minute".into()); }
    if duration_ms > MAX_INTERVAL_MS { return Err("interval cannot exceed 30 days".into()); }
    Ok(duration_ms)
}

fn parse_fixed<T: std::str::FromStr>(raw: Option<&str>, len: usize, label: &str, expr: &str) -> Result<T, String> {
    raw.filter(|s| s.len() == len).and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid {label} in '{expr}'"))
}

pub fn parse_once_ms(expr: &str, default_tz_offset_secs: i64) -> Result<u64, String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() { return Err("once timestamp cannot be empty".into()); }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse::<u64>().map_err(|_| format!("invalid epoch ms timestamp '{expr}'"));
    }
    let (date_part, time_and_tz) = trimmed.split_once('T').or_else(|| trimmed.split_once('t'))
        .ok_or_else(|| format!("invalid once timestamp '{expr}': expected epoch ms or YYYY-MM-DDTHH:MM[:SS][Z]"))?;
    let mut di = date_part.split('-');
    let year: i64 = parse_fixed(di.next(), 4, "year", expr)?;
    let month: u32 = parse_fixed(di.next(), 2, "month", expr)?;
    let day: u32 = parse_fixed(di.next(), 2, "day", expr)?;
    if di.next().is_some() { return Err(format!("invalid date format in '{expr}'")); }
    if !(1..=12).contains(&month) { return Err(format!("month {month} out of range in '{expr}'")); }
    let max_day = days_in_month(year, month);
    if day < 1 || day > max_day {
        return Err(format!("day {day} out of range 1..={max_day} for {year:04}-{month:02} in '{expr}'"));
    }
    let (time_part, tz_offset_secs) = split_iso_tz(time_and_tz, default_tz_offset_secs)?;
    let (hms_part, millis) = match time_part.split_once('.') {
        Some((hms, frac)) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid fractional seconds in '{expr}'"));
            }
            let padded = format!("{frac:0<3}");
            let ms: u64 = padded[..3].parse().map_err(|_| format!("invalid milliseconds in '{expr}'"))?;
            (hms, ms)
        }
        None => (time_part, 0),
    };
    let hms: Vec<&str> = hms_part.split(':').collect();
    if hms.len() != 2 && hms.len() != 3 { return Err(format!("invalid time format in '{expr}'")); }
    let hour: u32 = parse_fixed(Some(hms[0]), 2, "hour", expr)?;
    let minute: u32 = parse_fixed(Some(hms[1]), 2, "minute", expr)?;
    let second: u32 = if hms.len() == 3 { parse_fixed(Some(hms[2]), 2, "second", expr)? } else { 0 };
    if hour > 23 || minute > 59 || second > 59 {
        return Err(format!("time {hour:02}:{minute:02}:{second:02} out of range in '{expr}'"));
    }
    let local_secs = days_from_civil(year, month, day) * 86_400 + hour as i64 * 3_600 + minute as i64 * 60 + second as i64;
    let utc_secs = local_secs - tz_offset_secs;
    if utc_secs < 0 { return Err(format!("timestamp '{expr}' predates UNIX epoch")); }
    Ok((utc_secs as u64) * 1_000 + millis)
}

fn split_iso_tz(raw: &str, default_offset_secs: i64) -> Result<(&str, i64), String> {
    if let Some(stripped) = raw.strip_suffix(['Z', 'z']) { return Ok((stripped, 0)); }
    if let Some(idx) = raw.rfind(['+', '-']) {
        let sign = if raw.as_bytes()[idx] == b'-' { -1 } else { 1 };
        let tz = &raw[idx + 1..];
        let (h_str, m_str) = tz.split_once(':').ok_or_else(|| format!("invalid timezone offset '{tz}'"))?;
        if h_str.len() != 2 || m_str.len() != 2 { return Err(format!("invalid timezone offset '{tz}'")); }
        let h: i64 = h_str.parse().map_err(|_| format!("invalid timezone hour '{h_str}'"))?;
        let m: i64 = m_str.parse().map_err(|_| format!("invalid timezone minute '{m_str}'"))?;
        if h > 23 || m > 59 { return Err(format!("timezone offset out of range '{tz}'")); }
        return Ok((&raw[..idx], sign * (h * 3_600 + m * 60)));
    }
    Ok((raw, default_offset_secs))
}
#[cfg(test)]
mod tests {
    use super::*;

    fn utc_ms(y: i64, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> u64 {
        let days = days_from_civil(y, m, d);
        let secs = days * 86_400 + hh as i64 * 3_600 + mm as i64 * 60 + ss as i64;
        (secs as u64) * 1_000
    }

    #[test]
    fn calendar_round_trip_and_weekday() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(dow_from_days(0), 4); // Thursday

        // Leap day 2024-02-29 (Thursday)
        let d = days_from_civil(2024, 2, 29);
        assert_eq!(d, 19_782);
        assert_eq!(civil_from_days(d), (2024, 2, 29));
        assert_eq!(dow_from_days(d), 4);

        // 2026-01-04 was Sunday
        assert_eq!(dow_from_days(days_from_civil(2026, 1, 4)), 0);
    }

    #[test]
    fn cron_every_minute_is_strictly_after_after_ms() {
        let base = utc_ms(2026, 5, 10, 8, 30, 0);
        let next = compute_next_run_with_offset(&BotScheduleKind::Cron, "* * * * *", base, 0)
            .unwrap()
            .unwrap();
        assert_eq!(next, utc_ms(2026, 5, 10, 8, 31, 0));

        // Even 1ms past 08:30:00 still lands on 08:31:00.
        let next2 = compute_next_run_with_offset(&BotScheduleKind::Cron, "* * * * *", base + 1, 0)
            .unwrap()
            .unwrap();
        assert_eq!(next2, utc_ms(2026, 5, 10, 8, 31, 0));
    }

    #[test]
    fn cron_step_range_and_lists() {
        let base = utc_ms(2026, 5, 10, 8, 0, 0);
        let next = compute_next_run_with_offset(&BotScheduleKind::Cron, "*/15 * * * *", base, 0)
            .unwrap()
            .unwrap();
        assert_eq!(next, utc_ms(2026, 5, 10, 8, 15, 0));

        // Range with step: minutes 10-30/10 at hours 9,17
        let next2 = compute_next_run_with_offset(
            &BotScheduleKind::Cron,
            "10-30/10 9,17 * * *",
            utc_ms(2026, 5, 10, 9, 10, 0),
            0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(next2, utc_ms(2026, 5, 10, 9, 20, 0));

        let next3 = compute_next_run_with_offset(
            &BotScheduleKind::Cron,
            "10-30/10 9,17 * * *",
            utc_ms(2026, 5, 10, 9, 30, 0),
            0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(next3, utc_ms(2026, 5, 10, 17, 10, 0));
    }

    #[test]
    fn cron_dow_zero_and_seven_both_mean_sunday() {
        // 2026-01-03 is Saturday; 2026-01-04 is Sunday.
        let sat = utc_ms(2026, 1, 3, 12, 0, 0);
        let with_0 = compute_next_run_with_offset(&BotScheduleKind::Cron, "0 9 * * 0", sat, 0)
            .unwrap()
            .unwrap();
        let with_7 = compute_next_run_with_offset(&BotScheduleKind::Cron, "0 9 * * 7", sat, 0)
            .unwrap()
            .unwrap();
        assert_eq!(with_0, utc_ms(2026, 1, 4, 9, 0, 0));
        assert_eq!(with_7, with_0);
    }

    #[test]
    fn cron_weekday_range_skips_weekend() {
        // 2026-01-02 is Friday 18:00; next weekday 09:00 is Monday 2026-01-05 09:00.
        let fri = utc_ms(2026, 1, 2, 18, 0, 0);
        let next = compute_next_run_with_offset(&BotScheduleKind::Cron, "0 9 * * 1-5", fri, 0)
            .unwrap()
            .unwrap();
        assert_eq!(next, utc_ms(2026, 1, 5, 9, 0, 0));
    }

    #[test]
    fn cron_respects_timezone_offset() {
        // UTC+8: 09:00 local == 01:00 UTC.
        let tz = 8 * 3_600;
        let base = utc_ms(2026, 1, 5, 0, 30, 0); // 08:30 local
        let next = compute_next_run_with_offset(&BotScheduleKind::Cron, "0 9 * * *", base, tz)
            .unwrap()
            .unwrap();
        assert_eq!(next, utc_ms(2026, 1, 5, 1, 0, 0));
    }

    #[test]
    fn local_offset_is_plausible() {
        let offset = local_offset_secs();
        assert_eq!(offset % 60, 0, "offsets are whole minutes: {offset}");
        assert!(
            (-12 * 3_600..=14 * 3_600).contains(&offset),
            "offset out of range: {offset}"
        );
    }

    /// Regression guard: schedules used to be evaluated in UTC, so `0 9 * * *` fired at
    /// 17:00 on a UTC+8 host. The oracle here is Win32's own UTC -> local conversion, so
    /// an inverted sign in [`local_offset_secs_at`] cannot pass by being self-consistent.
    #[cfg(windows)]
    #[test]
    fn cron_schedule_follows_host_timezone() {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;

        if local_offset_secs() == 0 {
            return; // UTC host: nothing to distinguish here
        }

        let base = utc_ms(2026, 3, 10, 0, 0, 0);
        let scheduled = compute_next_run(&BotScheduleKind::Cron, "0 9 * * *", base)
            .unwrap()
            .unwrap();
        let utc = system_time_of(scheduled);
        let mut local = SYSTEMTIME::default();
        // SAFETY: both pointers reference `SYSTEMTIME` values owned by this frame.
        let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut local) };
        assert_ne!(ok, 0, "SystemTimeToTzSpecificLocalTime failed");
        assert_eq!(
            (local.wHour, local.wMinute),
            (9, 0),
            "expected 09:00 local wall clock for '0 9 * * *'"
        );
    }

    #[test]
    fn cron_month_rollover_and_year_wrap() {
        let dec = utc_ms(2026, 12, 31, 23, 30, 0);
        let next = compute_next_run_with_offset(&BotScheduleKind::Cron, "15 0 1 1 *", dec, 0)
            .unwrap()
            .unwrap();
        assert_eq!(next, utc_ms(2027, 1, 1, 0, 15, 0));
    }

    #[test]
    fn cron_invalid_expressions_fail() {
        for bad in [
            "",
            "* * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "10-5 * * * *",
            "abc * * * *",
        ] {
            assert!(
                compute_next_run(&BotScheduleKind::Cron, bad, 1_000_000).is_err(),
                "expected error for '{bad}'"
            );
        }
    }

    #[test]
    fn interval_parsing_and_bounds() {
        let base = 1_700_000_000_000u64;
        assert_eq!(
            compute_next_run(&BotScheduleKind::Interval, "30m", base).unwrap(),
            Some(base + 30 * MS_PER_MINUTE)
        );
        assert_eq!(
            compute_next_run(&BotScheduleKind::Interval, "2h", base).unwrap(),
            Some(base + 2 * MS_PER_HOUR)
        );
        assert_eq!(
            compute_next_run(&BotScheduleKind::Interval, "3d", base).unwrap(),
            Some(base + 3 * MS_PER_DAY)
        );
        assert_eq!(
            compute_next_run(&BotScheduleKind::Interval, "15", base).unwrap(),
            Some(base + 15 * MS_PER_MINUTE)
        );
        assert_eq!(
            compute_next_run(&BotScheduleKind::Interval, "30d", base).unwrap(),
            Some(base + 30 * MS_PER_DAY)
        );

        for bad in ["", "0m", "0", "31d", "721h", "10s", "-5m", "abc"] {
            assert!(
                compute_next_run(&BotScheduleKind::Interval, bad, base).is_err(),
                "expected error for interval '{bad}'"
            );
        }
    }

    #[test]
    fn once_timestamps_iso_and_epoch_ms() {
        let base = utc_ms(2026, 6, 1, 10, 0, 0);
        // Future ISO with Z
        assert_eq!(
            compute_next_run_with_offset(&BotScheduleKind::Once, "2026-06-01T12:30:00Z", base, 0)
                .unwrap(),
            Some(utc_ms(2026, 6, 1, 12, 30, 0))
        );
        // Future ISO without seconds
        assert_eq!(
            compute_next_run_with_offset(&BotScheduleKind::Once, "2026-06-01T12:30", base, 0)
                .unwrap(),
            Some(utc_ms(2026, 6, 1, 12, 30, 0))
        );
        // Past ISO returns Ok(None)
        assert_eq!(
            compute_next_run_with_offset(&BotScheduleKind::Once, "2026-06-01T09:59:59Z", base, 0)
                .unwrap(),
            None
        );
        // Equal timestamp returns Ok(None) (must be strictly after)
        assert_eq!(
            compute_next_run_with_offset(&BotScheduleKind::Once, "2026-06-01T10:00:00Z", base, 0)
                .unwrap(),
            None
        );
        // Epoch ms integer
        assert_eq!(
            compute_next_run(&BotScheduleKind::Once, &(base + 5_000).to_string(), base).unwrap(),
            Some(base + 5_000)
        );
        assert_eq!(
            compute_next_run(&BotScheduleKind::Once, &(base - 1).to_string(), base).unwrap(),
            None
        );

        // Invalid once values
        for bad in [
            "",
            "not-a-date",
            "2026-02-29T10:00Z",
            "2026-13-01T10:00Z",
            "2026-06-01T25:00Z",
        ] {
            assert!(
                compute_next_run(&BotScheduleKind::Once, bad, base).is_err(),
                "expected error for once '{bad}'"
            );
        }
    }
}
