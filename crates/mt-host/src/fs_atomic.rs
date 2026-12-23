//! Atomic filesystem write utilities.
//!
//! Writes via a unique sibling `.tmp` file + rename so readers never observe a
//! half-written file.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write bytes atomically using a unique sibling `.tmp` file + rename.
///
/// On Windows, `std::fs::rename` calls `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)`,
/// which atomically replaces an existing destination file. Retries briefly on
/// `PermissionDenied` to tolerate transient antivirus / indexer file locks.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = PathBuf::from(format!(
        "{}.{}.{}.tmp",
        path.display(),
        std::process::id(),
        seq
    ));

    fs::write(&tmp, bytes)
        .map_err(|e| format!("failed to write temp file {}: {e}", tmp.display()))?;

    let mut last_err = None;
    for attempt in 0..4 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(err) => {
                let retryable = err.kind() == std::io::ErrorKind::PermissionDenied;
                last_err = Some(err);
                if retryable && attempt < 3 {
                    std::thread::sleep(Duration::from_millis(10 * (attempt as u64 + 1)));
                    continue;
                }
                break;
            }
        }
    }

    let _ = fs::remove_file(&tmp);
    Err(format!(
        "failed to replace {}: {}",
        path.display(),
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".into())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-fs-atomic-test-{}-{}-{}",
            std::process::id(),
            label,
            seq
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn atomic_write_creates_parents_writes_and_overwrites_cleanly() {
        let dir = temp_dir("roundtrip");
        let target = dir.join("nested").join("config.json");

        atomic_write(&target, b"{\"v\":1}").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"v\":1}");

        atomic_write(&target, b"{\"v\":2}").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"v\":2}");

        let entries: Vec<String> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["config.json".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }
}
