//! Shared whitespace classes, JSON field extractors, regex helper, and ISO timestamp parsing.

use regex::Regex;
use serde_json::{Map, Value};

/// JavaScript `\s` / `\S` character classes.
pub(crate) const WS_CLASS: &str =
    r"[ \t\n\r\f\v\u{00A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]";
pub(crate) const NON_WS_CLASS: &str =
    r"[^ \t\n\r\f\v\u{00A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}]";

pub(crate) fn compile_regex(pattern: &str) -> Option<Regex> {
    Regex::new(pattern).ok()
}

pub(crate) fn js_is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

pub(crate) fn obj_get<'a>(obj: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    obj.and_then(|m| m.get(key))
}

pub(crate) fn obj_str<'a>(obj: Option<&'a Map<String, Value>>, key: &str) -> &'a str {
    obj_get(obj, key).and_then(Value::as_str).unwrap_or("")
}

pub(crate) fn obj_num(obj: Option<&Map<String, Value>>, key: &str) -> f64 {
    obj_get(obj, key).and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(0.0)
}

pub(crate) fn obj_list<'a>(obj: Option<&'a Map<String, Value>>, key: &str) -> &'a [Value] {
    obj_get(obj, key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

pub(crate) fn non_empty_val<'a>(v: Option<&'a Value>) -> Option<&'a str> {
    v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

/// JS `typeof value === 'number' ? value : Date.parse(value)` with NaN → 0.
pub(crate) fn parse_timestamp_ms(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => date_parse_ms(s).unwrap_or(0.0),
        _ => 0.0,
    }
}

fn parse_digits(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) { return None; }
    bytes.iter().try_fold(0u32, |acc, &b| acc.checked_mul(10)?.checked_add(u32::from(b - b'0')))
}

/// Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * m + 2) / 5 + i64::from(day) - 1;
    era * 146_097 + (yoe * 365 + yoe / 4 - yoe / 100 + doy) - 719_468
}

/// Parse ISO-8601 stamps (`YYYY-MM-DD`, optional time + fraction, optional `Z`/`±HH:MM`).
pub(crate) fn date_parse_ms(text: &str) -> Option<f64> {
    let b = text.trim().as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' { return None; }
    let (year, month, day) = (i64::from(parse_digits(&b[0..4])?), parse_digits(&b[5..7])?, parse_digits(&b[8..10])?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) { return None; }
    let (mut i, mut hour, mut minute, mut second, mut millis) = (10, 0u32, 0u32, 0u32, 0u32);
    if i < b.len() && matches!(b[i], b'T' | b't' | b' ') {
        i += 1;
        if b.len() < i + 8 || b[i + 2] != b':' || b[i + 5] != b':' { return None; }
        hour = parse_digits(&b[i..i + 2])?;
        minute = parse_digits(&b[i + 3..i + 5])?;
        second = parse_digits(&b[i + 6..i + 8])?;
        if hour > 23 || minute > 59 || second > 60 { return None; }
        i += 8;
        if i < b.len() && b[i] == b'.' {
            i += 1;
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            if i == start { return None; }
            let f = &b[start..i];
            millis = u32::from(f[0] - b'0') * 100
                + u32::from(f.get(1).map_or(0, |c| c - b'0')) * 10
                + u32::from(f.get(2).map_or(0, |c| c - b'0'));
        }
    }
    let mut offset_min = 0i64;
    if i < b.len() {
        match b[i] {
            b'Z' | b'z' => i += 1,
            b'+' | b'-' => {
                let sign = if b[i] == b'-' { -1 } else { 1 };
                let rest = &b[i + 1..];
                let (hh, mm) = if rest.len() >= 5 && rest[2] == b':' {
                    (parse_digits(&rest[0..2])?, parse_digits(&rest[3..5])?)
                } else if rest.len() >= 4 {
                    (parse_digits(&rest[0..2])?, parse_digits(&rest[2..4])?)
                } else {
                    return None;
                };
                if hh > 23 || mm > 59 { return None; }
                offset_min = sign * i64::from(hh * 60 + mm);
                i = b.len();
            }
            _ => return None,
        }
    }
    if i != b.len() { return None; }
    let total_ms = days_from_civil(year, month, day) * 86_400_000
        + i64::from(hour) * 3_600_000
        + i64::from(minute) * 60_000
        + i64::from(second) * 1_000
        + i64::from(millis)
        - offset_min * 60_000;
    Some(total_ms as f64)
}

pub(crate) fn iso_from_ms(ms: i64) -> String {
    let (y, m, d, h, min, s, millis) = utc_parts(ms);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{millis:03}Z")
}

pub(crate) fn utc_parts(ms: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let (millis, secs) = (ms.rem_euclid(1_000) as u32, ms.div_euclid(1_000));
    let (s, mins) = (secs.rem_euclid(60) as u32, secs.div_euclid(60));
    let (min, hrs) = (mins.rem_euclid(60) as u32, mins.div_euclid(60));
    let (h, days) = (hrs.rem_euclid(24) as u32, hrs.div_euclid(24));
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, h, min, s, millis)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn iso_timestamp_matches_js_date_parse() {
        assert_eq!(
            date_parse_ms("2026-11-25T01:00:00.000Z"),
            Some(1_795_568_400_000.0)
        );
        assert_eq!(date_parse_ms("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(
            date_parse_ms("2026-11-25T02:00:00+01:00"),
            date_parse_ms("2026-11-25T01:00:00Z")
        );
        assert_eq!(date_parse_ms("not a date"), None);
    }

    #[test]
    fn parse_timestamp_accepts_numbers_and_strings() {
        assert_eq!(parse_timestamp_ms(&json!(1234)), 1234.0);
        assert_eq!(
            parse_timestamp_ms(&json!("2026-11-25T01:00:00.000Z")),
            1_795_568_400_000.0
        );
        assert_eq!(parse_timestamp_ms(&json!(null)), 0.0);
    }
}
