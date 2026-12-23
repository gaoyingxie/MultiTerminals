//! The app's own log file — ported from the Electron main process at the Tauri
//! cutover.
//!
//! Why it exists (unchanged from the TypeScript): everything the main side knew
//! about a failure used to go to a console that a packaged build does not have, so
//! a startup failure, a state file that would not parse or a daemon that would not
//! spawn left no trace the user could find. The daemon has had its own log all
//! along; this is the same idea for the half of the app that owns the window.
//!
//! Deliberately tiny: it is written to from failure paths, including ones that run
//! before the window exists, so it may not assume anything is up yet — and a
//! logging failure must never become THE failure.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::paths;

/// Rotate once the file passes this, so a crash loop cannot fill the disk.
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Kept beside the rotated file: one generation is enough to see a repeat.
const KEEP_AS: &str = "app.log.1";

/// Append one timestamped, tagged line.
///
/// `scope` is a short stable tag ("config", "pty", "boot") so the file can be
/// skimmed and grepped rather than read: the point of a log is that a user can
/// paste the relevant part.
///
/// `detail` is a `&str` rather than an `impl Debug` because the original logged
/// `JSON.stringify(detail)`, and Rust's `{:?}` prints something else for the same
/// value (`{"a":1}` against `Object { a: 1 }`). A caller with a struct formats it.
pub fn log(scope: &str, message: &str, detail: Option<&str>) {
    let line = match detail {
        // `detail` is already a string where it crosses this boundary rather than
        // an `impl Debug`: `JSON.stringify` in the original prints a JSON object,
        // and `{:?}` in Rust prints a Rust one. Callers format it.
        Some(d) => format!("{} [{scope}] {message} {d}\n", timestamp()),
        None => format!("{} [{scope}] {message}\n", timestamp()),
    };
    write_line(&line);
}

fn write_line(line: &str) {
    let file = paths::log_path();
    let _ = append(&file, line);
    // Still visible in a dev terminal, where this used to be the only output.
    eprint!("{line}");
}

fn append(file: &Path, line: &str) -> std::io::Result<()> {
    rotate(file);
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut handle = OpenOptions::new().create(true).append(true).open(file)?;
    handle.write_all(line.as_bytes())
}

/// Rename the file aside once it is too big. A missing file, or one that cannot be
/// rotated, still gets appended to — that is the right move either way.
fn rotate(file: &Path) {
    let too_big = fs::metadata(file)
        .map(|m| m.len() >= MAX_BYTES)
        .unwrap_or(false);
    if !too_big {
        return;
    }
    if let Some(parent) = file.parent() {
        let _ = fs::rename(file, parent.join(KEEP_AS));
    }
}

/// `2026-09-23T06:46:25.961Z`, the same shape `Date#toISOString` gives.
///
/// Public because `state_file.rs` builds the same stamp into the name it moves an
/// unreadable `workspace.json` to, and the two must not drift into two formats.
pub fn timestamp() -> String {
    let now = std::time::SystemTime::now();
    let millis = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    multiterminals_protocol::iso8601(millis)
}

/// Record anything that escapes, so a crash is not silent either.
///
/// The TypeScript version re-threw after logging an uncaught exception, because
/// that is what Node does when nothing handles it. There is no equivalent here: a
/// panic in Tauri unwinds and is reported by the default hook, and the useful half
/// is the line on disk next to the user's workspace.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log("crash", "panic", Some(&info.to_string()));
        previous(info);
    }));
}
