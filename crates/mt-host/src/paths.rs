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
