//! The delivery ledger a chat tab keeps for what it sent and what it is holding.
//!
//! A chat send is not "delivered" because the bytes reached the agent's stdin: the
//! agent can refuse a prompt, hold it in a queue of its own, or take it into a turn
//! that never runs. This file owns the only durable record of those attempts, so a
//! tab that comes back after a restart can be told what is *known* — and, more
//! importantly, what is not.
//!
//! The renderer owns the schema (`src/renderer/chat-delivery.ts`); this side owns
//! the file. That split is deliberate: every decision about what counts as proof
//! lives in a pure module a test can pin, and the Rust half only has to be careful
//! about a name, a size and an atomic replace.
//!
//! Rules this store keeps, and why:
//!   - a tab id is REFUSED rather than sanitised, with the same shape rule
//!     `chat::is_session_id` uses — a silently rewritten id would read another
//!     tab's ledger;
//!   - a file that will not parse is MOVED ASIDE before `None` is returned, so the
//!     next write cannot silently overwrite the record a reader might have repaired
//!     (`state_file.rs` does the same for `workspace.json`);
//!   - writes go through `fs_atomic::atomic_write` (`.tmp` + rename), so a reader
//!     never sees half a ledger;
//!   - `null` deletes. There is no third command: a tab with nothing left to
//!     remember should not leave an empty file behind for the sweep to find.
//!
//! There is no SQLite here and no new dependency: the ledger is one small JSON
//! object per tab, rewritten whole, which is all a few dozen rows ever needed.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::fs_atomic::atomic_write;
use crate::log;
use crate::paths;

/// A ledger is a handful of rows of text. Past this the file is not a ledger any
/// more — it is a bug, and reading megabytes of it into a webview to fail on one
/// bad record would be the wrong way to find out.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// A ledger nobody touched for this long belongs to a tab that is gone. Longer than
/// the journal's week on purpose: a queue a reader left waiting over a holiday
/// should still be there when they come back.
const KEEP_DAYS: u64 = 30;

/// A tab id is a renderer-minted `s_<random>` — the same rule `chat::is_session_id`
/// applies to a pi session id, because both end up in a file name.
pub fn is_tab_id(id: &str) -> bool {
    match id.chars().next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == ':' || c == '_')
}

/// `<user data>/chat-delivery`: the one directory ledgers live in.
pub fn ledger_dir() -> PathBuf {
    paths::user_data_dir().join("chat-delivery")
}

/// `<user data>/chat-delivery/<tab id>.json`, or `None` for an id that is not one.
pub fn ledger_path(tab_id: &str) -> Option<PathBuf> {
    if !is_tab_id(tab_id) {
        return None;
    }
    Some(ledger_dir().join(format!("{tab_id}.json")))
}

/// This tab's ledger, or `None` when it has none (or had one that was unusable).
///
/// `None` is the honest answer to "is there anything to reconcile?", and the caller
/// must treat it as "nothing is known" rather than "nothing was sent": the second
/// is a claim this store cannot make.
pub fn read(tab_id: &str) -> Option<Value> {
    read_from(&ledger_path(tab_id)?)
}

/// The same read against an explicit path, so a test does not have to reach the
/// real user-data directory to prove what a half-written file does.
pub fn read_from(path: &Path) -> Option<Value> {
    let len = std::fs::metadata(path).ok()?.len();
    if len > MAX_BYTES {
        log::log(
            "chat-delivery",
            "a delivery ledger was larger than any ledger should be; moved aside",
            Some(&format!("{} bytes at {}", len, path.display())),
        );
        set_aside(path);
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Some(Value::Object(map)),
        Ok(_) => {
            set_aside(path);
            None
        }
        Err(error) => {
            log::log(
                "chat-delivery",
                "a delivery ledger did not parse; moved aside",
                Some(&error.to_string()),
            );
            set_aside(path);
            None
        }
    }
}

/// Replace this tab's ledger, or delete it when `value` is `null`.
///
/// A non-object value is refused rather than written: the reader expects an
/// object, and a renderer bug that wrote an array would cost the reader the whole
/// file on the next open (it would be set aside as unusable).
pub fn write(tab_id: &str, value: &Value) -> Result<(), String> {
    let path = ledger_path(tab_id).ok_or_else(|| "that is not a chat tab id".to_string())?;
    write_to(&path, value)
}

/// The same write against an explicit path.
pub fn write_to(path: &Path, value: &Value) -> Result<(), String> {
    if value.is_null() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            // Nothing to forget is success, not a failure worth a dialog.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("failed to remove {}: {error}", path.display())),
        };
    }
    if !value.is_object() {
        return Err("a delivery ledger has to be a JSON object".to_string());
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("failed to serialize {}: {error}", path.display()))?;
    atomic_write(path, text.as_bytes())
}

/// Move an unusable file out of the way, keeping it for whoever wants to look.
///
/// Returns where it went, so a caller that has somewhere to say so can say it.
pub fn set_aside(path: &Path) -> Option<PathBuf> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis())
        .unwrap_or(0);
    let target = PathBuf::from(format!("{}.bad-{stamp}", path.display()));
    match std::fs::rename(path, &target) {
        Ok(()) => Some(target),
        Err(error) => {
            log::log(
                "chat-delivery",
                "could not move an unusable delivery ledger aside",
                Some(&error.to_string()),
            );
            None
        }
    }
}

/// Delete ledgers nobody has touched for [`KEEP_DAYS`]. Called at startup; a
/// failure here is not worth a dialog — the next start tries again.
pub fn cleanup_stale() -> usize {
    let cutoff = match SystemTime::now().checked_sub(Duration::from_secs(KEEP_DAYS * 24 * 60 * 60))
    {
        Some(cutoff) => cutoff,
        None => return 0,
    };
    cleanup_before(&ledger_dir(), cutoff)
}

/// The testable half: remove `*.json` in `dir` modified before `cutoff`.
///
/// Only `.json`: a file set aside as `*.bad-<stamp>` is the record of a failure
/// someone may still want, and it is already out of the reader's way.
pub fn cleanup_before(dir: &Path, cutoff: SystemTime) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        if modified < cutoff && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mt-chat-delivery-{}-{}-{}",
            std::process::id(),
            label,
            stamp
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_tab_id_is_refused_rather_than_rewritten() {
        assert!(is_tab_id("s_ab12cd34efgh"));
        assert!(is_tab_id("a-b:c_d"));
        assert!(!is_tab_id(""));
        assert!(!is_tab_id("../escape"));
        assert!(!is_tab_id("-leading-dash"));
        assert!(!is_tab_id("has space"));
        assert!(!is_tab_id(&"x".repeat(129)));
        assert!(ledger_path("../escape").is_none());
    }

    #[test]
    fn a_missing_ledger_reads_as_nothing_known() {
        let dir = temp_dir("missing");
        let path = dir.join("s_tab.json");
        assert!(!path.exists());
        assert!(read_from(&path).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ledger_round_trips_and_null_deletes_it() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("s_tab.json");
        let value = serde_json::json!({ "version": 1, "sends": [{ "id": "u1", "text": "hi" }] });
        write_to(&path, &value).unwrap();
        assert_eq!(read_from(&path), Some(value));
        // The reader must never see the temp file `atomic_write` used.
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["s_tab.json".to_string()]);
        write_to(&path, &Value::Null).unwrap();
        assert!(!path.exists());
        // Deleting what is already gone is not a failure.
        write_to(&path, &Value::Null).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_object_write_is_refused_before_the_file_is_touched() {
        let dir = temp_dir("refuse");
        let path = dir.join("s_tab.json");
        let error = write_to(&path, &Value::Array(vec![])).unwrap_err();
        assert!(error.contains("JSON object"));
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_does_not_parse_reads_as_nothing_and_is_kept() {
        let dir = temp_dir("corrupt");
        let path = dir.join("s_tab.json");
        fs::write(&path, b"{ \"sends\": [").unwrap();
        assert!(read_from(&path).is_none());
        assert!(!path.exists());
        let kept = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".bad-"))
            .count();
        assert_eq!(kept, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_object_root_is_also_set_aside() {
        let dir = temp_dir("array");
        let path = dir.join("s_tab.json");
        fs::write(&path, b"[1, 2, 3]").unwrap();
        assert!(read_from(&path).is_none());
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unusable_file_is_moved_aside_and_kept() {
        let dir = temp_dir("aside");
        let path = dir.join("s_tab.json");
        fs::write(&path, b"{ not json").unwrap();
        let moved = set_aside(&path).expect("moved aside");
        assert!(!path.exists());
        assert!(moved.exists());
        assert!(moved.to_string_lossy().contains(".bad-"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_json_is_swept() {
        let dir = temp_dir("sweep");
        let ledger = dir.join("s_tab.json");
        let aside = dir.join("s_tab.json.bad-1");
        fs::write(&ledger, b"{}").unwrap();
        fs::write(&aside, b"{}").unwrap();
        let cutoff = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(cleanup_before(&dir, cutoff), 1);
        assert!(!ledger.exists());
        assert!(aside.exists());
        let _ = fs::remove_dir_all(&dir);
    }

}
