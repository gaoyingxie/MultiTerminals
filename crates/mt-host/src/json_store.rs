//! Unified atomic JSON and JSONL persistence backed by [`crate::fs_atomic`] and [`crate::lock::LockOrRecover`].
//!
//! Covers the common persistence contract across `mt-core` and plugins:
//! - Atomic sibling `.tmp` + rename writes (never leaving truncated files).
//! - UTF-8 BOM tolerance when reading files edited by external Windows tools.
//! - Automatic quarantine of corrupt JSON files to `<file>.bad-<timestamp>` with fallback to `Default`.
//! - Poison-tolerant `LockedStore<T>` whose [`LockedStore::mutate`] persists before committing
//!   to in-memory state so a failed write never tears memory and disk apart.
//! - Append-only and atomic-rewrite JSONL helpers for logs and ledgers.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::fs_atomic::atomic_write;
use crate::lock::LockOrRecover;
use crate::log;

static QUARANTINE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Move an unreadable or corrupt file aside to `<path>.bad-<timestamp>` so the caller
/// can recover with defaults without destroying forensic data.
///
/// If a sibling backup with the same timestamp already exists, appends a monotonic
/// sequence suffix instead of overwriting it.
pub fn set_aside_corrupt(path: &Path, label: &str) -> Option<PathBuf> {
    let stamp = log::timestamp().replace([':', '.'], "-");
    let mut target = PathBuf::from(format!("{}.bad-{stamp}", path.display()));
    if target.exists() {
        let seq = QUARANTINE_SEQ.fetch_add(1, Ordering::Relaxed);
        target = PathBuf::from(format!("{}.bad-{stamp}-{seq}", path.display()));
    }
    match fs::rename(path, &target) {
        Ok(()) => {
            let shown = target.to_string_lossy().into_owned();
            log::log(label, "corrupt store quarantined to", Some(&shown));
            Some(target)
        }
        Err(err) => {
            log::log(
                label,
                "failed to quarantine corrupt store file",
                Some(&err.to_string()),
            );
            None
        }
    }
}

/// Outcome of loading a [`JsonStore`] with corruption diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadReport<T> {
    /// Loaded value, or `T::default()` when the file was absent or corrupt.
    pub value: T,
    /// Human-readable parse/read error when recovery fell back to defaults.
    pub error: Option<String>,
    /// Path the unreadable file was moved to, if quarantine succeeded.
    pub quarantine_path: Option<PathBuf>,
}

impl<T> LoadReport<T> {
    /// True when the file was either missing or parsed cleanly with no fallback error.
    pub fn is_clean(&self) -> bool {
        self.error.is_none()
    }
}

/// Stateless handle to a single JSON document on disk.
pub struct JsonStore<T> {
    path: PathBuf,
    label: String,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Clone for JsonStore<T> {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            label: self.label.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T> fmt::Debug for JsonStore<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonStore")
            .field("path", &self.path)
            .field("label", &self.label)
            .finish()
    }
}

impl<T> JsonStore<T> {
    /// Create a store bound to `path`. `label` tags log messages emitted on corruption.
    pub fn new(path: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            label: label.into(),
            _marker: PhantomData,
        }
    }

    /// Underlying filesystem path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Log tag associated with this store.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// True if the store file currently exists on disk.
    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    /// Remove the backing file if present. Missing files succeed silently.
    pub fn remove(&self) -> Result<(), String> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(format!("failed to remove {}: {err}", self.path.display())),
        }
    }
}

impl<T: DeserializeOwned> JsonStore<T> {
    /// Strictly read and deserialize the file without quarantining on failure.
    ///
    /// Returns `Ok(None)` when the file does not exist.
    pub fn load_strict(&self) -> Result<Option<T>, String> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(format!("failed to read {}: {err}", self.path.display()));
            }
        };
        let clean = text.strip_prefix('\u{feff}').unwrap_or(&text);
        serde_json::from_str::<T>(clean)
            .map(Some)
            .map_err(|err| format!("failed to parse {}: {err}", self.path.display()))
    }
}

impl<T: DeserializeOwned + Default> JsonStore<T> {
    /// Load the document, quarantining corrupt JSON to `<path>.bad-<ts>` and returning
    /// `T::default()` along with diagnostic metadata.
    pub fn load_with_report(&self) -> LoadReport<T> {
        match self.load_strict() {
            Ok(Some(value)) => LoadReport {
                value,
                error: None,
                quarantine_path: None,
            },
            Ok(None) => LoadReport {
                value: T::default(),
                error: None,
                quarantine_path: None,
            },
            Err(problem) => {
                log::log(&self.label, "store unreadable; restoring defaults", Some(&problem));
                let quarantine_path = if self.path.exists() {
                    set_aside_corrupt(&self.path, &self.label)
                } else {
                    None
                };
                LoadReport {
                    value: T::default(),
                    error: Some(problem),
                    quarantine_path,
                }
            }
        }
    }

    /// Load the document, quarantining corrupt JSON and falling back to `T::default()`.
    pub fn load(&self) -> T {
        self.load_with_report().value
    }
}

impl<T: Serialize> JsonStore<T> {
    /// Serialize as pretty-printed JSON and persist atomically via `.tmp` + rename.
    pub fn save(&self, value: &T) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(value)
            .map_err(|err| format!("failed to serialize {}: {err}", self.path.display()))?;
        atomic_write(&self.path, &bytes)
    }

    /// Serialize as compact JSON and persist atomically via `.tmp` + rename.
    pub fn save_compact(&self, value: &T) -> Result<(), String> {
        let bytes = serde_json::to_vec(value)
            .map_err(|err| format!("failed to serialize {}: {err}", self.path.display()))?;
        atomic_write(&self.path, &bytes)
    }
}

/// In-memory state paired with a [`JsonStore`] under a poison-recovering [`Mutex`].
///
/// All lock acquisitions go through [`LockOrRecover::lock_or_recover`], so a panic on
/// another thread never permanently locks out readers or writers.
pub struct LockedStore<T> {
    store: JsonStore<T>,
    state: Mutex<T>,
}

impl<T: fmt::Debug> fmt::Debug for LockedStore<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LockedStore")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl<T> LockedStore<T> {
    /// Wrap an existing [`JsonStore`] and initial state value without touching disk.
    pub fn from_store(store: JsonStore<T>, initial: T) -> Self {
        Self {
            store,
            state: Mutex::new(initial),
        }
    }

    /// Underlying filesystem path.
    pub fn path(&self) -> &Path {
        self.store.path()
    }

    /// Log tag associated with the underlying store.
    pub fn label(&self) -> &str {
        self.store.label()
    }

    /// Borrow the underlying [`JsonStore`] handle.
    pub fn store(&self) -> &JsonStore<T> {
        &self.store
    }

    /// Run a read-only projection under the poison-recovering lock.
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        let guard = self.state.lock_or_recover();
        f(&guard)
    }

    /// Clone a point-in-time snapshot of the in-memory state.
    pub fn snapshot(&self) -> T
    where
        T: Clone,
    {
        self.state.lock_or_recover().clone()
    }
}

impl<T: DeserializeOwned + Default> LockedStore<T> {
    /// Open (or initialize with `T::default()`) a locked store from `path`.
    pub fn open(path: impl Into<PathBuf>, label: impl Into<String>) -> Self {
        let store = JsonStore::new(path, label);
        let initial = store.load();
        Self::from_store(store, initial)
    }

    /// Open a locked store and also return any corruption error and quarantine path.
    pub fn open_with_report(
        path: impl Into<PathBuf>,
        label: impl Into<String>,
    ) -> (Self, Option<String>, Option<PathBuf>) {
        let store = JsonStore::new(path, label);
        let report = store.load_with_report();
        let locked = Self::from_store(store, report.value);
        (locked, report.error, report.quarantine_path)
    }

    /// Reload state from disk under the lock, replacing the in-memory copy.
    pub fn reload(&self) -> LoadReport<T>
    where
        T: Clone,
    {
        let mut guard = self.state.lock_or_recover();
        let report = self.store.load_with_report();
        *guard = report.value.clone();
        report
    }
}

impl<T: Serialize> LockedStore<T> {
    /// Apply `f` to a cloned draft under the lock, persist atomically, and commit the draft
    /// to memory only if both `f` and the atomic disk write succeed.
    ///
    /// Guarantees memory and disk stay consistent on validation or I/O errors.
    pub fn mutate<R>(&self, f: impl FnOnce(&mut T) -> Result<R, String>) -> Result<R, String>
    where
        T: Clone,
    {
        let mut guard = self.state.lock_or_recover();
        let mut draft = guard.clone();
        let result = f(&mut draft)?;
        self.store.save(&draft)?;
        *guard = draft;
        Ok(result)
    }

    /// Mutate the locked state in place and atomically persist it when `f` returns `Ok`.
    ///
    /// Prefer [`Self::mutate`] when `T: Clone` so failed saves leave memory untouched;
    /// use `mutate_in_place` only for large non-`Clone` state structs.
    pub fn mutate_in_place<R>(
        &self,
        f: impl FnOnce(&mut T) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut guard = self.state.lock_or_recover();
        let result = f(&mut guard)?;
        self.store.save(&guard)?;
        Ok(result)
    }

    /// Persist `next` atomically and replace the in-memory state on success.
    pub fn replace(&self, next: T) -> Result<(), String> {
        let mut guard = self.state.lock_or_recover();
        self.store.save(&next)?;
        *guard = next;
        Ok(())
    }
}

/// Append one serialized JSON record followed by `\n` to a JSONL file, creating parent
/// directories if needed.
pub fn append_jsonl<T: Serialize>(path: &Path, record: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create directory {}: {err}", parent.display()))?;
    }
    let mut line = serde_json::to_string(record)
        .map_err(|err| format!("failed to serialize JSONL record for {}: {err}", path.display()))?;
    line.push('\n');

    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|err| format!("failed to open {}: {err}", path.display()))?;
    file.write_all(line.as_bytes())
        .map_err(|err| format!("failed to append to {}: {err}", path.display()))
}

/// Read all valid records from a JSONL file, silently skipping blank or truncated/corrupt lines.
///
/// Missing files return `Ok(Vec::new())`.
pub fn read_jsonl_lossy<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("failed to open {}: {err}", path.display())),
    };
    let reader = BufReader::new(file);
    let mut records = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.map_err(|err| {
            format!(
                "failed to read line {} of {}: {err}",
                idx + 1,
                path.display()
            )
        })?;
        let trimmed = if idx == 0 {
            line.strip_prefix('\u{feff}').unwrap_or(&line).trim()
        } else {
            line.trim()
        };
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(record) = serde_json::from_str::<T>(trimmed) {
            records.push(record);
        }
    }
    Ok(records)
}

/// Read all records from a JSONL file, returning an error with line number if any non-empty
/// line fails to deserialize.
///
/// Missing files return `Ok(Vec::new())`.
pub fn read_jsonl_strict<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>, String> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(format!("failed to open {}: {err}", path.display())),
    };
    let reader = BufReader::new(file);
    let mut records = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line.map_err(|err| {
            format!(
                "failed to read line {} of {}: {err}",
                idx + 1,
                path.display()
            )
        })?;
        let trimmed = if idx == 0 {
            line.strip_prefix('\u{feff}').unwrap_or(&line).trim()
        } else {
            line.trim()
        };
        if trimmed.is_empty() {
            continue;
        }
        let record = serde_json::from_str::<T>(trimmed).map_err(|err| {
            format!(
                "failed to parse line {} of {}: {err}",
                idx + 1,
                path.display()
            )
        })?;
        records.push(record);
    }
    Ok(records)
}

/// Rewrite an entire JSONL file atomically via [`atomic_write`].
pub fn write_jsonl_atomic<T: Serialize>(path: &Path, records: &[T]) -> Result<(), String> {
    let mut buf = String::new();
    for record in records {
        let line = serde_json::to_string(record).map_err(|err| {
            format!("failed to serialize JSONL record for {}: {err}", path.display())
        })?;
        buf.push_str(&line);
        buf.push('\n');
    }
    atomic_write(path, buf.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::sync::Arc;
    use std::thread;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct SampleDoc {
        version: u32,
        items: Vec<String>,
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-json-store-test-{}-{tag}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn json_store_roundtrips_atomically_and_tolerates_bom() {
        let dir = temp_dir("roundtrip");
        let file = dir.join("nested").join("sample.json");
        let store: JsonStore<SampleDoc> = JsonStore::new(&file, "test-store");

        assert!(!store.exists());
        let missing = store.load_with_report();
        assert!(missing.is_clean());
        assert_eq!(missing.value, SampleDoc::default());

        let doc = SampleDoc {
            version: 2,
            items: vec!["alpha".into(), "beta".into()],
        };
        store.save(&doc).unwrap();
        assert!(store.exists());
        assert_eq!(store.load(), doc);

        // No leftover sibling .tmp files.
        let siblings: Vec<String> = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(siblings, vec!["sample.json".to_string()]);

        // UTF-8 BOM prefix must still deserialize cleanly.
        let with_bom = format!("\u{feff}{}", serde_json::to_string(&doc).unwrap());
        fs::write(&file, with_bom.as_bytes()).unwrap();
        let bom_report = store.load_with_report();
        assert!(bom_report.is_clean());
        assert_eq!(bom_report.value, doc);

        store.remove().unwrap();
        assert!(!store.exists());
        // Removing twice is idempotent.
        store.remove().unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_json_is_quarantined_without_clobbering_earlier_backups() {
        let dir = temp_dir("corrupt");
        let file = dir.join("state.json");
        let store: JsonStore<SampleDoc> = JsonStore::new(&file, "test-corrupt");

        fs::write(&file, b"{ broken json").unwrap();
        let first = store.load_with_report();
        assert!(!first.is_clean());
        assert_eq!(first.value, SampleDoc::default());
        let backup1 = first.quarantine_path.expect("first backup path");
        assert!(backup1.exists());
        assert!(backup1.to_string_lossy().contains("state.json.bad-"));
        assert!(!file.exists());

        // Write a second corrupt payload immediately; backup must not overwrite backup1.
        fs::write(&file, b"still broken").unwrap();
        let second = store.load_with_report();
        assert!(!second.is_clean());
        let backup2 = second.quarantine_path.expect("second backup path");
        assert!(backup2.exists());
        assert_ne!(backup1, backup2);
        assert_eq!(fs::read(&backup1).unwrap(), b"{ broken json");
        assert_eq!(fs::read(&backup2).unwrap(), b"still broken");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_store_mutate_rolls_back_on_error_and_persists_on_success() {
        let dir = temp_dir("locked-mutate");
        let file = dir.join("locked.json");
        let store: LockedStore<SampleDoc> = LockedStore::open(&file, "test-locked");

        store
            .mutate(|doc| {
                doc.version = 1;
                doc.items.push("first".into());
                Ok(())
            })
            .unwrap();
        assert_eq!(store.snapshot().items, vec!["first".to_string()]);

        // Returning Err after mutating the draft must leave memory & disk untouched.
        let err = store
            .mutate(|doc| {
                doc.items.push("rolled-back".into());
                Err::<(), String>("validation failed".into())
            })
            .unwrap_err();
        assert_eq!(err, "validation failed");
        assert_eq!(store.snapshot().items, vec!["first".to_string()]);

        let disk: SampleDoc = JsonStore::new(&file, "verify").load();
        assert_eq!(disk.items, vec!["first".to_string()]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_store_handles_concurrent_mutations_and_recovers_from_poison() {
        let dir = temp_dir("concurrent");
        let file = dir.join("concurrent.json");
        let store = Arc::new(LockedStore::<SampleDoc>::open(&file, "test-concurrent"));

        let mut handles = Vec::new();
        for i in 0..8 {
            let s = Arc::clone(&store);
            handles.push(thread::spawn(move || {
                s.mutate(|doc| {
                    doc.version += 1;
                    doc.items.push(format!("worker-{i}"));
                    Ok(())
                })
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let snap = store.snapshot();
        assert_eq!(snap.version, 8);
        assert_eq!(snap.items.len(), 8);

        // Poison the inner Mutex by panicking inside `read`, then confirm recovery works.
        let s_poison = Arc::clone(&store);
        let _ = thread::spawn(move || {
            s_poison.read(|_| panic!("simulated panic while holding lock"));
        })
        .join();

        assert_eq!(store.read(|doc| doc.version), 8);
        store
            .mutate(|doc| {
                doc.version += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(store.snapshot().version, 9);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn jsonl_helpers_handle_append_lossy_strict_and_atomic_rewrite() {
        let dir = temp_dir("jsonl");
        let file = dir.join("events.jsonl");

        assert!(read_jsonl_lossy::<SampleDoc>(&file).unwrap().is_empty());
        assert!(read_jsonl_strict::<SampleDoc>(&file).unwrap().is_empty());

        let a = SampleDoc {
            version: 1,
            items: vec!["one".into()],
        };
        let b = SampleDoc {
            version: 2,
            items: vec!["two".into()],
        };
        append_jsonl(&file, &a).unwrap();
        append_jsonl(&file, &b).unwrap();

        assert_eq!(read_jsonl_strict::<SampleDoc>(&file).unwrap(), vec![a.clone(), b.clone()]);

        // Inject a blank line and a corrupted trailing line.
        let mut raw = fs::read_to_string(&file).unwrap();
        raw.push_str("\n{truncated\n");
        fs::write(&file, raw).unwrap();

        assert_eq!(read_jsonl_lossy::<SampleDoc>(&file).unwrap(), vec![a.clone(), b.clone()]);
        let strict_err = read_jsonl_strict::<SampleDoc>(&file).unwrap_err();
        assert!(strict_err.contains("line 4"), "unexpected error: {strict_err}");

        // Atomic rewrite heals the file cleanly.
        write_jsonl_atomic(&file, &[b.clone()]).unwrap();
        assert_eq!(read_jsonl_strict::<SampleDoc>(&file).unwrap(), vec![b]);

        let _ = fs::remove_dir_all(&dir);
    }
}
