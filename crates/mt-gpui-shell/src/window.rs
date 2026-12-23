//! Window title formatting, attention helpers and platform capability probes.

/// The product name shown in the title bar and notifications.
pub const APP_NAME: &str = "MultiTerminals";

/// The main window's title for the active project and tab: `MultiTerminals — Project — Tab`.
pub fn window_title(project: Option<&str>, tab: Option<&str>) -> String {
    let mut parts: Vec<&str> = [project, tab]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return APP_NAME.to_string();
    }
    if parts[0] != APP_NAME {
        parts.insert(0, APP_NAME);
    }
    parts.join(" — ")
}

/// `MT_HEADLESS=1` semantics, factored so it can be tested without touching the environment.
pub fn headless_from_value(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Whether this run is a headless test harness (`MT_HEADLESS=1`).
pub fn is_headless() -> bool {
    headless_from_value(std::env::var("MT_HEADLESS").ok().as_deref())
}

/// What the current target can do, so callers can degrade instead of failing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlatformCapabilities {
    pub window_flash: bool,
    pub system_notification_sound: bool,
    pub bundled_sounds: bool,
    pub open_path: bool,
    pub open_url: bool,
}

pub fn platform_capabilities() -> PlatformCapabilities {
    PlatformCapabilities {
        window_flash: cfg!(windows),
        system_notification_sound: cfg!(windows),
        bundled_sounds: true,
        open_path: true,
        open_url: true,
    }
}

pub fn platform_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "other"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_with_no_parts_is_the_app_name() {
        assert_eq!(window_title(None, None), "MultiTerminals");
        assert_eq!(window_title(Some(""), Some("   ")), "MultiTerminals");
    }

    #[test]
    fn title_includes_project_and_tab_in_order() {
        assert_eq!(window_title(Some("MultiTerminals"), Some("Claude")), "MultiTerminals — Claude");
        assert_eq!(window_title(Some("My Project"), Some("PowerShell")), "MultiTerminals — My Project — PowerShell");
        assert_eq!(window_title(Some("My Project"), None), "MultiTerminals — My Project");
    }

    #[test]
    fn title_trims_and_skips_empty_parts() {
        assert_eq!(window_title(Some("  "), Some("  Claude  ")), "MultiTerminals — Claude");
        assert_eq!(window_title(Some("Project"), Some("")), "MultiTerminals — Project");
    }

    #[test]
    fn headless_value_matches_the_env_convention() {
        assert!(headless_from_value(Some("1")));
        assert!(!headless_from_value(Some("0")));
        assert!(!headless_from_value(Some("true")));
        assert!(!headless_from_value(Some("")));
        assert!(!headless_from_value(None));
    }

    #[test]
    fn bundled_sounds_and_openers_are_always_available() {
        let capabilities = platform_capabilities();
        assert!(capabilities.bundled_sounds);
        assert!(capabilities.open_path);
        assert!(capabilities.open_url);
        assert_eq!(capabilities.window_flash, cfg!(windows));
        assert_eq!(capabilities.system_notification_sound, cfg!(windows));
    }

    #[test]
    fn platform_name_is_known() {
        assert!(["windows", "macos", "linux", "other"].contains(&platform_name()));
        assert_eq!(APP_NAME, "MultiTerminals");
    }

    #[test]
    fn platform_name_matches_the_target() {
        if cfg!(windows) {
            assert_eq!(platform_name(), "windows");
        } else if cfg!(target_os = "macos") {
            assert_eq!(platform_name(), "macos");
        } else if cfg!(target_os = "linux") {
            assert_eq!(platform_name(), "linux");
        } else {
            assert_eq!(platform_name(), "other");
        }
    }
}
