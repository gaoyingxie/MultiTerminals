//! Disk reader and write-stability debounced reload helpers for `.pptx` files.

use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use mt_plugin_pptx_reviewer::{validate_document_bytes, validate_document_path};

/// Metadata fingerprint used by the 500 ms stat poller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// Pure bookkeeping shared (behind an `Arc<Mutex<_>>`) by the file watcher and
/// toolbar manual reloads so:
/// 1. a manual reload that already applied stamp S2 suppresses the watcher's next
///    poll of S2 (no duplicate reload 500 ms later), and
/// 2. out-of-order completion of two rapid manual reloads never lets an older
///    read overwrite a newer one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReloadStampTracker {
    last_applied: Option<FileStamp>,
    manual_seq: u64,
}

impl ReloadStampTracker {
    pub fn new(initial: Option<FileStamp>) -> Self {
        Self {
            last_applied: initial,
            manual_seq: 0,
        }
    }

    pub fn last_applied(&self) -> Option<FileStamp> {
        self.last_applied
    }

    pub fn manual_seq(&self) -> u64 {
        self.manual_seq
    }

    /// Whether the watcher should read and apply `observed` from disk.
    pub fn needs_watch_reload(&self, observed: FileStamp, missing_reported: bool) -> bool {
        missing_reported || self.last_applied != Some(observed)
    }

    /// Register a manual Reload click, invalidating all older in-flight reads.
    pub fn begin_manual_reload(&mut self) -> u64 {
        self.manual_seq = self.manual_seq.wrapping_add(1);
        self.manual_seq
    }

    /// Apply a completed manual read only if `seq` is still the latest click;
    /// records `stamp` so the watcher does not reload it a second time.
    pub fn complete_manual_reload(&mut self, seq: u64, stamp: FileStamp) -> bool {
        if seq != self.manual_seq {
            return false;
        }
        self.last_applied = Some(stamp);
        true
    }

    /// Record a stamp applied by initial load or by the watcher itself.
    pub fn record_applied(&mut self, stamp: FileStamp) {
        self.last_applied = Some(stamp);
    }
}

/// Read the current `(len, modified)` stamp of `path` without reading file contents.
pub fn stat_file(path: &Path) -> Result<FileStamp, String> {
    let meta = std::fs::metadata(path)
        .map_err(|err| format!("Could not access presentation file: {err}"))?;
    if !meta.is_file() {
        return Err("Presentation path is no longer a regular file.".to_string());
    }
    Ok(FileStamp {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// Read and validate a presentation file from disk (extension, ≤ 64 MiB, ZIP magic).
pub fn read_validated_document(path: &Path) -> Result<(Arc<[u8]>, FileStamp), String> {
    let _len = validate_document_path(path)?;
    let stamp = stat_file(path)?;
    let raw = std::fs::read(path)
        .map_err(|err| format!("Could not read presentation file: {err}"))?;
    validate_document_bytes(&raw)?;
    Ok((Arc::from(raw.into_boxed_slice()), stamp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn validates_good_zip_file_and_rejects_bad_bytes() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("mt-reviewer-watch-{stamp}"));
        let _ = std::fs::create_dir_all(&dir);

        let good = dir.join("ok.pptx");
        std::fs::write(&good, b"PK\x03\x04fake-zip-content").expect("write");
        let (bytes, meta) = read_validated_document(&good).expect("read good");
        assert_eq!(bytes.as_ref(), b"PK\x03\x04fake-zip-content");
        assert_eq!(meta.len, 20);

        let bad = dir.join("bad.pptx");
        std::fs::write(&bad, b"not-a-zip").expect("write");
        assert!(read_validated_document(&bad).is_err());

        let wrong_ext = dir.join("old.ppt");
        std::fs::write(&wrong_ext, b"PK\x03\x04fake").expect("write");
        assert!(read_validated_document(&wrong_ext).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn stamp(len: u64, secs: u64) -> FileStamp {
        FileStamp {
            len,
            modified: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
        }
    }

    #[test]
    fn manual_reload_updates_shared_stamp_so_watcher_does_not_reload_twice() {
        let s1 = stamp(100, 10);
        let s2 = stamp(200, 20);
        let mut tracker = ReloadStampTracker::new(Some(s1));
        assert!(!tracker.needs_watch_reload(s1, false));

        let seq = tracker.begin_manual_reload();
        assert!(tracker.complete_manual_reload(seq, s2));
        // 500 ms later the watcher stats S2 on disk: must skip it.
        assert!(!tracker.needs_watch_reload(s2, false));
        // A genuinely newer on-disk write S3 still triggers a watcher reload.
        let s3 = stamp(300, 30);
        assert!(tracker.needs_watch_reload(s3, false));
        tracker.record_applied(s3);
        assert!(!tracker.needs_watch_reload(s3, false));
        // A previously reported missing-file condition is re-checked even on same stamp.
        assert!(tracker.needs_watch_reload(s3, true));
    }

    #[test]
    fn overlapping_manual_reloads_only_apply_the_latest_sequence() {
        let s1 = stamp(100, 10);
        let s2 = stamp(200, 20);
        let s3 = stamp(300, 30);
        let mut tracker = ReloadStampTracker::new(Some(s1));

        let first = tracker.begin_manual_reload();
        let second = tracker.begin_manual_reload();
        assert_ne!(first, second);
        // Second (newer) click finishes first and applies S3.
        assert!(tracker.complete_manual_reload(second, s3));
        // First (older, slower) disk read finishes later with S2: rejected.
        assert!(!tracker.complete_manual_reload(first, s2));
        assert_eq!(tracker.last_applied(), Some(s3));
        // Watcher also won't re-apply S3 after the manual reload.
        assert!(!tracker.needs_watch_reload(s3, false));
    }
}
