//! Where the app keeps its files.
//!
//! **Hard constraint 5 in docs/tauri-migration.md, and the reason this is a module
//! of its own rather than three calls to `app.path()`.** Electron's
//! `app.getPath('userData')` resolves to `%APPDATA%\<productName>`; Tauri's
//! `app_data_dir()` resolves to `%APPDATA%\<identifier>`. Point either at the wrong
//! name and an upgrade wipes every project, tab and layout the user had — silently,
//! with the old file still on disk where nothing looks for it.
//!
//! So the directory is named here, once, as a literal: `MultiTerminals` is
//! Electron's `productName` (package.json:3) and is therefore where every 0.4.x
//! workspace already lives. The Tauri `identifier`
//! is deliberately NOT asked for it — `com.local.multiterminals` is a bundle id,
//! not a directory name, and letting it decide would be exactly the mistake this
//! module exists to prevent.
//!
//! `MT_USER_DATA_DIR` overrides it, and exists for the same reason the harness used
//! to pass Chromium `--user-data-dir`: `scripts/ui-check.ps1` writes a fixture
//! `workspace.json` and must not touch the real one. Tauri has no equivalent flag,
//! so the override is an environment variable the shell reads.

use std::path::PathBuf;

/// The directory name Electron has been using since 0.1.0. Do not rename.
const ELECTRON_PRODUCT_NAME: &str = "MultiTerminals";

/// `%APPDATA%\MultiTerminals`, or `MT_USER_DATA_DIR` when the harness set it.
pub fn user_data_dir() -> PathBuf {
    if let Some(dir) = override_dir() {
        return dir;
    }
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    PathBuf::from(appdata).join(ELECTRON_PRODUCT_NAME)
}

/// The test harness's override, or `None` in a normal run.
///
/// An empty or whitespace-only value counts as unset: `MT_USER_DATA_DIR=` is a
/// plausible accident in a shell script, and silently using the drive root would be
/// a much worse outcome than ignoring it.
pub fn override_dir() -> Option<PathBuf> {
    let raw = std::env::var("MT_USER_DATA_DIR").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

/// `workspace.json` — the file the whole workspace lives in.
pub fn state_path() -> PathBuf {
    user_data_dir().join("workspace.json")
}

/// `app.log`.
pub fn log_path() -> PathBuf {
    user_data_dir().join("app.log")
}

/// `handoffs/` — where continuation documents are written.
///
/// The directory is created when a document is first written (`write_handoff`), not here.
pub fn handoffs_dir() -> PathBuf {
    user_data_dir().join("handoffs")
}

/// `browser-profile/` — isolated persistent WebView2 user-data profile for the
/// standalone local browser window. Never shares state with system Edge/Chrome.
pub fn browser_profile_dir() -> PathBuf {
    user_data_dir().join("browser-profile")
}

/// The user's home directory, for `~/…` paths in terminal output.
pub fn home_dir() -> String {
    std::env::var("USERPROFILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let drive = std::env::var("HOMEDRIVE").ok()?;
            let path = std::env::var("HOMEPATH").ok()?;
            Some(format!("{drive}{path}"))
        })
        .unwrap_or_default()
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::LockOrRecover;
    use std::ffi::OsString;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: Option<&str>) -> Self {
            let previous = std::env::var_os(key);
            match value {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
            Self { key, previous }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn browser_profile_dir_follows_mt_user_data_dir_and_stays_isolated() {
        let _lock = ENV_LOCK.lock_or_recover();
        let custom = std::env::temp_dir().join("mt-browser-profile-test-isolated");
        let custom_str = custom.to_string_lossy().to_string();
        let _guard = EnvVarGuard::set("MT_USER_DATA_DIR", Some(&custom_str));

        let profile = browser_profile_dir();
        assert_eq!(profile, custom.join("browser-profile"));
        let lowered = profile.to_string_lossy().to_ascii_lowercase();
        assert!(!lowered.contains("microsoft\\edge"));
        assert!(!lowered.contains("microsoft/edge"));
        assert!(!lowered.contains("google\\chrome"));
        assert!(!lowered.contains("google/chrome"));
    }

    #[test]
    fn browser_profile_dir_falls_back_under_product_data_dir_when_unset() {
        let _lock = ENV_LOCK.lock_or_recover();
        let _guard = EnvVarGuard::set("MT_USER_DATA_DIR", None);

        let profile = browser_profile_dir();
        assert_eq!(profile, user_data_dir().join("browser-profile"));
        assert_eq!(
            profile.file_name().and_then(|s| s.to_str()),
            Some("browser-profile")
        );
        let lowered = profile.to_string_lossy().to_ascii_lowercase();
        assert!(lowered.contains("multiterminals"));
        assert!(!lowered.contains("microsoft\\edge"));
        assert!(!lowered.contains("google\\chrome"));
    }
}
