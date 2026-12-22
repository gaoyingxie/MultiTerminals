//! Shared pure formatting helpers for relative times, durations, byte sizes,
//! token counts, compact numbers, USD costs and ellipsised file paths.

/// Format an epoch millisecond timestamp relative to `now_ms`.
pub fn format_relative_time(ts_ms: Option<u64>, now_ms: u64) -> String {
    let Some(ts) = ts_ms else {
        return "—".to_string();
    };
    if ts == 0 {
        return "—".to_string();
    }
    let delta_secs = now_ms.saturating_sub(ts) / 1_000;
    if delta_secs < 45 {
        "just now".to_string()
    } else if delta_secs < 3_600 {
        format!("{}m ago", (delta_secs / 60).max(1))
    } else if delta_secs < 86_400 {
        format!("{}h ago", delta_secs / 3_600)
    } else if delta_secs < 86_400 * 30 {
        format!("{}d ago", delta_secs / 86_400)
    } else {
        format!("{}mo ago", (delta_secs / (86_400 * 30)).max(1))
    }
}

/// Format a millisecond duration compactly (`420ms`, `12s`, `2m 15s`, `1h 4m`).
pub fn format_duration_ms(ms: u64) -> String {
    if ms < 1_000 {
        return format!("{ms}ms");
    }
    let total_secs = ms / 1_000;
    if total_secs < 60 {
        return format!("{total_secs}s");
    }
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    if mins < 60 {
        if secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {secs}s")
        }
    } else {
        let hours = mins / 60;
        let rem_mins = mins % 60;
        if rem_mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {rem_mins}m")
        }
    }
}

/// Format a byte count into human-readable units (`0 B`, `1.5 KB`, `12.3 MB`, `2.1 GB`).
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let value = bytes as f64;
    if value < MB {
        format!("{:.1} KB", value / KB)
    } else if value < GB {
        format!("{:.1} MB", value / MB)
    } else {
        format!("{:.2} GB", value / GB)
    }
}

/// Format LLM token counts compactly (`850`, `1.2k`, `145k`, `1.25M`).
pub fn format_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    if tokens < 100_000 {
        return format!("{:.1}k", tokens as f64 / 1_000.0);
    }
    if tokens < 1_000_000 {
        return format!("{}k", tokens / 1_000);
    }
    format!("{:.2}M", tokens as f64 / 1_000_000.0)
}

/// Format general UI counts compactly (`42`, `1.2k`, `3.4M`).
pub fn format_count(count: u64) -> String {
    if count < 1_000 {
        count.to_string()
    } else if count < 1_000_000 {
        let k = count as f64 / 1_000.0;
        if count % 1_000 == 0 {
            format!("{}k", count / 1_000)
        } else {
            format!("{k:.1}k")
        }
    } else {
        let m = count as f64 / 1_000_000.0;
        format!("{m:.1}M")
    }
}

/// Format a USD cost figure (`$0.00`, `<$0.01`, `$0.12`, `$1.45`).
pub fn format_cost_usd(cost_usd: f64) -> String {
    if !cost_usd.is_finite() || cost_usd <= 0.0 {
        return "$0.00".to_string();
    }
    if cost_usd < 0.01 {
        return "<$0.01".to_string();
    }
    if cost_usd < 10.0 {
        format!("${cost_usd:.2}")
    } else {
        format!("${cost_usd:.1}")
    }
}

/// Elide a long filesystem path to at most `max_chars` characters while keeping
/// the drive/root prefix and trailing filename (plus parent when space allows).
pub fn elide_path(path: &str, max_chars: usize) -> String {
    let trimmed = path.trim();
    let total = trimmed.chars().count();
    if total <= max_chars || max_chars == 0 {
        return trimmed.to_string();
    }
    if max_chars <= 3 {
        return trimmed.chars().take(max_chars).collect();
    }
    let sep = if trimmed.contains('\\') && !trimmed.contains('/') {
        '\\'
    } else {
        '/'
    };
    let segments: Vec<&str> = trimmed.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    if segments.len() >= 3 {
        let prefix = if trimmed.starts_with('/') {
            format!("/{}", segments[0])
        } else {
            segments[0].to_string()
        };
        let last = segments[segments.len() - 1];
        let prev = segments[segments.len() - 2];
        let two_tail = format!("{prefix}{sep}…{sep}{prev}{sep}{last}");
        if two_tail.chars().count() <= max_chars {
            return two_tail;
        }
        let one_tail = format!("{prefix}{sep}…{sep}{last}");
        if one_tail.chars().count() <= max_chars {
            return one_tail;
        }
    }
    let tail_len = max_chars.saturating_sub(1);
    let tail: String = trimmed
        .chars()
        .skip(total.saturating_sub(tail_len))
        .collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_time_covers_none_zero_and_all_units() {
        let now = 1_700_000_000_000u64;
        assert_eq!(format_relative_time(None, now), "—");
        assert_eq!(format_relative_time(Some(0), now), "—");
        assert_eq!(format_relative_time(Some(now - 10_000), now), "just now");
        assert_eq!(format_relative_time(Some(now + 5_000), now), "just now");
        assert_eq!(format_relative_time(Some(now - 180_000), now), "3m ago");
        assert_eq!(
            format_relative_time(Some(now - 2 * 3_600_000), now),
            "2h ago"
        );
        assert_eq!(
            format_relative_time(Some(now - 4 * 86_400_000), now),
            "4d ago"
        );
        assert_eq!(
            format_relative_time(Some(now - 65 * 86_400_000), now),
            "2mo ago"
        );
    }

    #[test]
    fn duration_formats_ms_seconds_minutes_and_hours() {
        assert_eq!(format_duration_ms(0), "0ms");
        assert_eq!(format_duration_ms(450), "450ms");
        assert_eq!(format_duration_ms(12_300), "12s");
        assert_eq!(format_duration_ms(120_000), "2m");
        assert_eq!(format_duration_ms(135_000), "2m 15s");
        assert_eq!(format_duration_ms(3_600_000), "1h");
        assert_eq!(format_duration_ms(3_840_000), "1h 4m");
    }

    #[test]
    fn bytes_tokens_counts_and_cost_format_cleanly() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1_536), "1.5 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GB");

        assert_eq!(format_tokens(850), "850");
        assert_eq!(format_tokens(1_250), "1.2k");
        assert_eq!(format_tokens(145_000), "145k");
        assert_eq!(format_tokens(1_250_000), "1.25M");

        assert_eq!(format_count(42), "42");
        assert_eq!(format_count(2_000), "2k");
        assert_eq!(format_count(1_250), "1.2k");
        assert_eq!(format_count(3_400_000), "3.4M");

        assert_eq!(format_cost_usd(0.0), "$0.00");
        assert_eq!(format_cost_usd(-1.0), "$0.00");
        assert_eq!(format_cost_usd(f64::NAN), "$0.00");
        assert_eq!(format_cost_usd(0.003), "<$0.01");
        assert_eq!(format_cost_usd(0.45), "$0.45");
        assert_eq!(format_cost_usd(12.34), "$12.3");
    }

    #[test]
    fn elide_path_keeps_root_and_trailing_segments() {
        assert_eq!(elide_path("src/lib.rs", 30), "src/lib.rs");
        let win = r"C:\Users\dev\Projects\MultiTerminals\src-tauri\crates\mt-gpui-ui\src\lib.rs";
        let medium = elide_path(win, 24);
        assert!(medium.chars().count() <= 24, "got {medium}");
        assert!(medium.starts_with(r"C:\…\"));
        assert!(medium.ends_with("lib.rs"));

        let tight = elide_path(win, 14);
        assert!(tight.chars().count() <= 14, "got {tight}");
        assert!(tight.ends_with("lib.rs"));

        let unix = "/home/user/workspace/project/crates/ui/src/modal.rs";
        let u = elide_path(unix, 24);
        assert!(u.chars().count() <= 24, "got {u}");
        assert!(u.starts_with("/home/…/"));
        assert!(u.ends_with("modal.rs"));
    }
}
