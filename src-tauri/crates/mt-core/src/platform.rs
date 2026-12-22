//! OS capability boundary replacing the three Tauri plugins.
//!
//! In the Tauri shell these map to `tauri-plugin-dialog` (pick_directories),
//! `tauri-plugin-opener` (open_path_default / open_url), and
//! `tauri-plugin-clipboard-manager` (clipboard text). The GPUI shell implements
//! them with `rfd`, `open`/`ShellExecuteW`, `arboard`, and `FlashWindowEx`.

/// System capabilities that differ per UI shell but not per platform contract.
///
/// Every method answers `Result` so a failing OS call degrades to a user-facing
/// error instead of taking the UI down.
pub trait PlatformOps: Send + Sync + 'static {
    /// Show the native folder picker. Empty when the user cancels.
    fn pick_directories(&self) -> Result<Vec<String>, String>;

    /// Open a path with the OS default handler (Explorer / associated app).
    fn open_path_default(&self, path: &str) -> Result<(), String>;

    /// Open a URL in the default browser.
    fn open_url(&self, url: &str) -> Result<(), String>;

    /// Read plain text from the system clipboard.
    fn read_clipboard_text(&self) -> Result<String, String>;

    /// Write plain text to the system clipboard.
    fn write_clipboard_text(&self, text: &str) -> Result<(), String>;

    /// Flash the main window's taskbar button to pull attention.
    fn flash_window(&self) -> Result<(), String>;
}

/// PlatformOps that reports every capability as unavailable (headless/tests).
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailablePlatformOps;

impl PlatformOps for UnavailablePlatformOps {
    fn pick_directories(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn open_path_default(&self, _path: &str) -> Result<(), String> {
        Err("platform capability unavailable".into())
    }

    fn open_url(&self, _url: &str) -> Result<(), String> {
        Err("platform capability unavailable".into())
    }

    fn read_clipboard_text(&self) -> Result<String, String> {
        Err("platform capability unavailable".into())
    }

    fn write_clipboard_text(&self, _text: &str) -> Result<(), String> {
        Err("platform capability unavailable".into())
    }

    fn flash_window(&self) -> Result<(), String> {
        Err("platform capability unavailable".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_platform_degrades() {
        let ops = UnavailablePlatformOps;
        assert_eq!(ops.pick_directories().unwrap(), Vec::<String>::new());
        assert!(ops.open_url("https://example.com").is_err());
        assert!(ops.read_clipboard_text().is_err());
        assert!(ops.write_clipboard_text("x").is_err());
        assert!(ops.flash_window().is_err());
    }
}
