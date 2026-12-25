//! Per-file comment persistence under `<user_data_dir>/pptx-review/`.
//!
//! Uses atomic `.tmp` + rename writes via `mt_host::fs_atomic::atomic_write`,
//! enforces a 4 MiB ledger ceiling, and moves aside corrupt or oversized files
//! rather than silently overwriting them (mirroring `chat_delivery.rs`).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use mt_host::fs_atomic::atomic_write;
use mt_host::log;
use mt_host::paths;

use super::model::{clean_comment_values, MAX_COMMENTS};

/// Hard size cap on one presentation's comment ledger (4 MiB).
pub const MAX_LEDGER_BYTES: usize = 4 * 1024 * 1024;
const MAX_FILE_KEY_BYTES: usize = 4096;

/// JSON payload stored on disk and returned by `loadComments`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredComments {
    pub file_key: String,
    pub comments: Vec<Value>,
    pub updated_at: Option<u64>,
}

/// `<user data>/pptx-review`: directory holding per-file comment ledgers.
pub fn review_dir() -> PathBuf {
    paths::user_data_dir().join("pptx-review")
}

/// SHA-256 hex filename for `file_key`.
pub fn storage_file_path(dir: &Path, file_key: &str) -> Result<PathBuf, String> {
    let key = validate_file_key(file_key)?;
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(dir.join(format!("{hex}.json")))
}

fn validate_file_key(file_key: &str) -> Result<&str, String> {
    let trimmed = file_key.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_FILE_KEY_BYTES {
        return Err("Invalid comment file key".to_string());
    }
    Ok(trimmed)
}

/// Load stored comments for `file_key` from `<user data>/pptx-review/`.
pub fn load_comments(file_key: &str) -> Result<StoredComments, String> {
    load_comments_in(&review_dir(), file_key)
}

/// Testable load against an explicit storage directory.
pub fn load_comments_in(dir: &Path, file_key: &str) -> Result<StoredComments, String> {
    let key = validate_file_key(file_key)?;
    let path = storage_file_path(dir, key)?;
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StoredComments {
                file_key: key.to_string(),
                comments: Vec::new(),
                updated_at: None,
            });
        }
        Err(err) => return Err(format!("Failed to inspect comment storage: {err}")),
    };

    if meta.len() > MAX_LEDGER_BYTES as u64 {
        log::log(
            "pptx-review",
            "comment ledger exceeded 4 MiB cap; moving aside",
            Some(&format!("{} bytes at {}", meta.len(), path.display())),
        );
        set_aside(&path);
        return Ok(StoredComments {
            file_key: key.to_string(),
            comments: Vec::new(),
            updated_at: None,
        });
    }

    let text = std::fs::read_to_string(&path).map_err(|err| format!("Failed to read comment file: {err}"))?;
    match serde_json::from_str::<StoredComments>(&text) {
        Ok(stored) => {
            let comments = clean_comment_values(&stored.comments, MAX_COMMENTS).unwrap_or_default();
            Ok(StoredComments {
                file_key: key.to_string(),
                comments,
                updated_at: stored.updated_at,
            })
        }
        Err(_) => {
            log::log(
                "pptx-review",
                "corrupt comment ledger JSON; moving aside",
                Some(&path.display().to_string()),
            );
            set_aside(&path);
            Ok(StoredComments {
                file_key: key.to_string(),
                comments: Vec::new(),
                updated_at: None,
            })
        }
    }
}

/// Persist comments for `file_key` into `<user data>/pptx-review/`.
pub fn save_comments(file_key: &str, comments: &[Value]) -> Result<usize, String> {
    save_comments_in(&review_dir(), file_key, comments)
}

/// Testable save against an explicit storage directory.
pub fn save_comments_in(dir: &Path, file_key: &str, comments: &[Value]) -> Result<usize, String> {
    let key = validate_file_key(file_key)?;
    let cleaned = clean_comment_values(comments, MAX_COMMENTS)?;
    let count = cleaned.len();
    let updated_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let record = StoredComments {
        file_key: key.to_string(),
        comments: cleaned,
        updated_at: Some(updated_at),
    };
    let serialized =
        serde_json::to_vec(&record).map_err(|err| format!("Failed to serialize comment data: {err}"))?;
    if serialized.len() > MAX_LEDGER_BYTES {
        return Err("Comment data exceeds the 4 MiB limit".to_string());
    }
    let path = storage_file_path(dir, key)?;
    atomic_write(&path, &serialized).map_err(|err| format!("Failed to save comments: {err}"))?;
    Ok(count)
}

fn set_aside(path: &Path) {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let backup = path.with_file_name(format!("{name}.corrupt-{stamp}"));
    let _ = std::fs::rename(path, backup);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mt-pptx-review-{label}-{}-{stamp}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn round_trips_comments_and_handles_missing_file() {
        let dir = temp_dir("roundtrip");
        let empty = load_comments_in(&dir, "d:/repo::a.pptx").expect("load empty");
        assert!(empty.comments.is_empty());
        assert!(empty.updated_at.is_none());

        let comments = vec![json!({
            "id": "c1",
            "slideIndex": 0,
            "mode": "element",
            "text": "Adjust font size",
            "status": "pending"
        })];
        let count = save_comments_in(&dir, "d:/repo::a.pptx", &comments).expect("save");
        assert_eq!(count, 1);

        let loaded = load_comments_in(&dir, "d:/repo::a.pptx").expect("load");
        assert_eq!(loaded.comments.len(), 1);
        assert_eq!(loaded.comments[0]["text"], "Adjust font size");
        assert!(loaded.updated_at.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_and_oversized_ledgers_are_moved_aside() {
        let dir = temp_dir("corrupt");
        let key = "abs:d:/external/deck.pptx";
        let path = storage_file_path(&dir, key).expect("path");
        std::fs::write(&path, b"{not valid json").expect("write corrupt");

        let loaded = load_comments_in(&dir, key).expect("recover");
        assert!(loaded.comments.is_empty());
        assert!(!path.exists(), "corrupt ledger should be renamed aside");

        // Oversized save rejected before touching disk.
        let huge = vec![json!({ "text": "x".repeat(7000) }); 700];
        assert!(save_comments_in(&dir, key, &huge).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn late_save_for_previous_file_never_overwrites_current_file_ledger() {
        let dir = temp_dir("late-save-isolation");
        let key_a = "abs:d:/decks/a.pptx";
        let key_b = "abs:d:/decks/b.pptx";

        // File A open: user leaves a comment; user switches to B before A's save lands.
        save_comments_in(&dir, key_b, &[json!({ "id": "b1", "text": "B ledger" })]).expect("save B");
        // Late save from page A arrives after B is open: writes strictly to A's `fileKey` ledger.
        save_comments_in(&dir, key_a, &[json!({ "id": "a1", "text": "Late A comment" })])
            .expect("late save A");

        let loaded_a = load_comments_in(&dir, key_a).expect("load A");
        let loaded_b = load_comments_in(&dir, key_b).expect("load B");
        assert_eq!(loaded_a.comments.len(), 1);
        assert_eq!(loaded_a.comments[0]["text"], "Late A comment");
        assert_eq!(loaded_b.comments.len(), 1);
        assert_eq!(loaded_b.comments[0]["text"], "B ledger");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
