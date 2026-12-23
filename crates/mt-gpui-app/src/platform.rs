//! `mt_core::platform::PlatformOps` for the GPUI shell.
//!
//! The Tauri shell maps these to three plugins; the GPUI shell maps them to
//! plain crates and Win32 calls:
//!
//! - folder picker → `rfd::FileDialog::pick_folders`
//! - open path / URL → `open::that_detached`
//! - clipboard → `arboard::Clipboard`
//! - flash window → `FlashWindowEx(FLASHW_ALL | FLASHW_TIMERNOFG)` on the main
//!   window's HWND (captured from GPUI's `HasWindowHandle`), falling back to
//!   the foreground window when no handle has been recorded.
//!
//! Headless runs (`MT_HEADLESS=1`) skip the picker, opening and flashing so a
//! smoke test never pops OS UI; clipboard access still works.

use std::sync::atomic::{AtomicIsize, Ordering};

use mt_core::platform::PlatformOps;

/// GPUI-shell implementation of the OS capability boundary.
#[derive(Debug)]
pub struct GpuiPlatform {
    hwnd: AtomicIsize,
    headless: bool,
}

impl GpuiPlatform {
    pub fn new() -> Self {
        Self::with_headless(std::env::var("MT_HEADLESS").as_deref() == Ok("1"))
    }

    pub fn with_headless(headless: bool) -> Self {
        Self { hwnd: AtomicIsize::new(0), headless }
    }

    pub fn is_headless(&self) -> bool { self.headless }

    /// Record the main window's HWND so `flash_window` targets it.
    pub fn set_hwnd(&self, hwnd: isize) { self.hwnd.store(hwnd, Ordering::Relaxed); }

    pub fn hwnd(&self) -> isize { self.hwnd.load(Ordering::Relaxed) }

    /// Unminimize, show, and bring the main window to the foreground at the OS
    /// level (second-instance wake and Windows toast click). Safe no-op in
    /// headless mode or before a window handle has been captured.
    pub fn reveal_window(&self) -> Result<(), String> {
        if self.headless { return Ok(()); }
        reveal_main_window(self.hwnd())
    }
}

impl Default for GpuiPlatform {
    fn default() -> Self { Self::new() }
}

/// Reject empty, NUL-bearing, or non-absolute paths before handing them to the
/// OS shell (matches 0.9.91 `commands.rs:331-335`).
pub fn validate_open_path(path: &str) -> Result<(), String> {
    if path.trim().is_empty() { return Err("path is empty".into()); }
    if path.contains('\0') { return Err("path contains a NUL byte".into()); }
    if !std::path::Path::new(path).is_absolute() {
        return Err(format!("path is not absolute: {path}"));
    }
    Ok(())
}

/// Only allow `http://`, `https://`, and `mailto:` URLs before handing them to
/// the OS shell (matches 0.9.91 `commands.rs:344-351`).
pub fn validate_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() { return Err("url is empty".into()); }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(format!("url contains whitespace: {url}"));
    }
    let lower = trimmed.to_ascii_lowercase();
    let allowed = lower.starts_with("https://")
        || lower.starts_with("http://")
        || (lower.starts_with("mailto:") && trimmed.len() > "mailto:".len());
    if !allowed { return Err(format!("unsupported url scheme in: {url}")); }
    Ok(())
}

fn open_clipboard() -> Result<arboard::Clipboard, String> {
    arboard::Clipboard::new().map_err(|e| format!("clipboard unavailable: {e}"))
}

impl PlatformOps for GpuiPlatform {
    fn pick_directories(&self) -> Result<Vec<String>, String> {
        if self.headless { return Ok(Vec::new()); }
        let picked = rfd::FileDialog::new().pick_folders().unwrap_or_default();
        Ok(picked.into_iter().map(|p| p.to_string_lossy().into_owned()).collect())
    }

    fn open_path_default(&self, path: &str) -> Result<(), String> {
        validate_open_path(path)?;
        if self.headless { return Ok(()); }
        open::that_detached(path).map_err(|e| format!("failed to open {path}: {e}"))
    }

    fn open_url(&self, url: &str) -> Result<(), String> {
        validate_url(url)?;
        if self.headless { return Ok(()); }
        open::that_detached(url).map_err(|e| format!("failed to open {url}: {e}"))
    }

    fn read_clipboard_text(&self) -> Result<String, String> {
        open_clipboard()?.get_text().map_err(|e| format!("failed to read clipboard text: {e}"))
    }

    fn write_clipboard_text(&self, text: &str) -> Result<(), String> {
        open_clipboard()?.set_text(text.to_owned()).map_err(|e| format!("failed to write clipboard text: {e}"))
    }

    fn flash_window(&self) -> Result<(), String> {
        if self.headless { return Ok(()); }
        flash_main_window(self.hwnd())
    }
}

#[cfg(windows)]
fn flash_main_window(hwnd: isize) -> Result<(), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FlashWindowEx, GetForegroundWindow, FLASHWINFO, FLASHW_ALL, FLASHW_TIMERNOFG,
    };
    let target = if hwnd != 0 {
        hwnd as windows_sys::Win32::Foundation::HWND
    } else {
        unsafe { GetForegroundWindow() }
    };
    if target.is_null() { return Err("no window handle to flash".into()); }
    let info = FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd: target,
        dwFlags: FLASHW_ALL | FLASHW_TIMERNOFG,
        uCount: 3,
        dwTimeout: 0,
    };
    unsafe { FlashWindowEx(&info); }
    Ok(())
}

#[cfg(windows)]
fn reveal_main_window(hwnd: isize) -> Result<(), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
    };
    if hwnd == 0 { return Ok(()); }
    let target = hwnd as windows_sys::Win32::Foundation::HWND;
    unsafe {
        ShowWindow(target, if IsIconic(target) != 0 { SW_RESTORE } else { SW_SHOW });
        SetForegroundWindow(target);
    }
    Ok(())
}

#[cfg(not(windows))]
fn reveal_main_window(_hwnd: isize) -> Result<(), String> { Ok(()) }

#[cfg(not(windows))]
fn flash_main_window(_hwnd: isize) -> Result<(), String> {
    Err("flash_window is only implemented on Windows".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_accepts_real_urls_and_rejects_junk() {
        assert!(validate_url("https://example.com/path?q=1").is_ok());
        assert!(validate_url("http://localhost:3000").is_ok());
        assert!(validate_url("mailto:someone@example.com").is_ok());
        assert!(validate_url("").is_err());
        assert!(validate_url("   ").is_err());
        assert!(validate_url("example.com").is_err());
        assert!(validate_url("https:example.com").is_err());
        assert!(validate_url("https://exa mple.com").is_err());
        assert!(validate_url("1bad://x").is_err());
    }

    #[test]
    fn path_validation_rejects_empty_and_nul() {
        assert!(validate_open_path("C:\\Users\\demo").is_ok());
        assert!(validate_open_path("").is_err());
        assert!(validate_open_path("   ").is_err());
        assert!(validate_open_path("C:\\bad\0path").is_err());
    }

    #[test]
    fn headless_platform_skips_os_side_effects() {
        let ops = GpuiPlatform::with_headless(true);
        assert!(ops.is_headless());
        assert_eq!(ops.pick_directories().unwrap(), Vec::<String>::new());
        assert!(ops.open_path_default("C:\\demo").is_ok());
        assert!(ops.open_url("https://example.com").is_ok());
        assert!(ops.flash_window().is_ok());
        // Validation still runs in headless mode.
        assert!(ops.open_url("not a url").is_err());
        assert!(ops.open_path_default("").is_err());
    }

    #[test]
    fn hwnd_round_trips_through_the_platform() {
        let ops = GpuiPlatform::with_headless(true);
        assert_eq!(ops.hwnd(), 0);
        ops.set_hwnd(0x1234);
        assert_eq!(ops.hwnd(), 0x1234);
        // Invalid inputs are rejected before any OS call even when not headless.
        let ops = GpuiPlatform::with_headless(false);
        assert!(ops.open_url("example.com").is_err());
        assert!(ops.open_path_default("").is_err());
    }

    #[test]
    fn url_and_path_validation_enforce_security_boundaries() {
        // P1-15 regression: only http/https/mailto URLs and absolute paths allowed.
        assert!(validate_url("file:///C:/Windows/win.ini").is_err());
        assert!(validate_url("javascript:alert(1)").is_err());
        assert!(validate_url("ms-msdt://foo").is_err());
        assert!(validate_url("smb://server/share").is_err());
        assert!(validate_url("mailto:").is_err());
        assert!(validate_open_path("relative/path.rs").is_err());
        assert!(validate_open_path("./file.txt").is_err());
    }

    #[test]
    fn reveal_window_is_safe_in_headless_and_without_hwnd() {
        // P1-2 regression.
        assert!(GpuiPlatform::with_headless(true).reveal_window().is_ok());
        assert!(GpuiPlatform::with_headless(false).reveal_window().is_ok());
    }
}
