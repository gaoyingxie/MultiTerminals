//! Sidecar memory tidy-up snapshots stored outside each bot home.
//!
//! History lives at `<bots_dir>/memory-history/<bot_id>.json` so a bot's own
//! file tools cannot tamper with or delete it. Writes use atomic `.tmp` +
//! rename, and history retains only the most recent snapshots.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use mt_host::json_store::JsonStore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_MEMORY_SNAPSHOTS: usize = 20;
pub const MEMORY_HISTORY_DIR: &str = "memory-history";

/// One before/after snapshot of `MEMORY.md` produced by a tidy-up run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub before_content: String,
    #[serde(default)]
    pub after_content: String,
    #[serde(default)]
    pub added_lines: usize,
    #[serde(default)]
    pub removed_lines: usize,
    #[serde(default)]
    pub undone: bool,
}

/// Persisted per-bot sidecar document.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryHistoryFile {
    #[serde(default)]
    pub last_tidy_fingerprint: Option<String>,
    #[serde(default)]
    pub last_tidy_at: Option<u64>,
    #[serde(default)]
    pub snapshots: Vec<MemorySnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryDiffKind {
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryDiffLine {
    pub kind: MemoryDiffKind,
    pub text: String,
}

pub fn history_dir(bots_dir: &Path) -> PathBuf {
    bots_dir.join(MEMORY_HISTORY_DIR)
}

pub fn history_path(bots_dir: &Path, bot_id: &str) -> Result<PathBuf, String> {
    let trimmed = bot_id.trim();
    if trimmed.is_empty()
        || trimmed != bot_id
        || trimmed == "."
        || trimmed == ".."
        || trimmed.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '?' | '*' | '"' | '<' | '>' | '|')
        })
    {
        return Err(format!("invalid bot id for memory history: '{bot_id}'"));
    }
    Ok(history_dir(bots_dir).join(format!("{bot_id}.json")))
}

fn history_store(bots_dir: &Path, bot_id: &str) -> Result<JsonStore<MemoryHistoryFile>, String> {
    Ok(JsonStore::new(history_path(bots_dir, bot_id)?, "bots"))
}

pub fn load_history(bots_dir: &Path, bot_id: &str) -> MemoryHistoryFile {
    let Ok(store) = history_store(bots_dir, bot_id) else {
        return MemoryHistoryFile::default();
    };
    store.load()
}

pub fn save_history(
    bots_dir: &Path,
    bot_id: &str,
    history: &MemoryHistoryFile,
) -> Result<(), String> {
    let store = history_store(bots_dir, bot_id)?;
    let mut trimmed = history.clone();
    trimmed.snapshots.truncate(MAX_MEMORY_SNAPSHOTS);
    store.save(&trimmed)
}

pub fn list_memory_history(
    bots_dir: &Path,
    bot_id: &str,
) -> Result<Vec<MemorySnapshot>, String> {
    let _ = history_path(bots_dir, bot_id)?;
    let mut snapshots = load_history(bots_dir, bot_id).snapshots;
    snapshots.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(snapshots)
}

pub fn read_memory_file(bot_home: &Path) -> Result<String, String> {
    let path = bot_home.join("MEMORY.md");
    match fs::read_to_string(&path) {
        Ok(content) => Ok(content),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(format!("failed to read {}: {err}", path.display())),
    }
}

fn file_mtime_ms(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Content + mtime fingerprint of `MEMORY.md` and `memory/*.md`.
///
/// Returns an empty string when there is no meaningful memory content yet so
/// scheduled tidy-up can skip without spending model quota.
pub fn memory_fingerprint(bot_home: &Path) -> String {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let memory = bot_home.join("MEMORY.md");
    if memory.is_file() {
        files.push(("MEMORY.md".to_string(), memory));
    }
    if let Ok(entries) = fs::read_dir(bot_home.join("memory")) {
        let mut notes: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter(|entry| entry.file_type().map(|ft| ft.is_file()).unwrap_or(false))
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                (name.ends_with(".md") && !name.starts_with('.')).then(|| {
                    (format!("memory/{name}"), entry.path())
                })
            })
            .collect();
        notes.sort_by(|a, b| a.0.cmp(&b.0));
        files.extend(notes);
    }

    let mut hasher = Sha256::new();
    let mut has_content = false;
    for (rel, path) in files {
        let Ok(bytes) = fs::read(&path) else { continue };
        if String::from_utf8_lossy(&bytes).chars().any(|c| !c.is_whitespace()) {
            has_content = true;
        }
        let mtime = fs::metadata(&path).map(|m| file_mtime_ms(&m)).unwrap_or(0);
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        hasher.update(mtime.to_le_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    if !has_content {
        return String::new();
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn content_lines(content: &str) -> Vec<&str> {
    content.lines().collect()
}

/// Minimal line-level LCS diff producing only changed `-` / `+` rows.
pub fn diff_changes(before: &str, after: &str) -> Vec<MemoryDiffLine> {
    let old = content_lines(before);
    let new = content_lines(after);
    let mut prefix = 0usize;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let (mut old_end, mut new_end) = (old.len(), new.len());
    while old_end > prefix && new_end > prefix && old[old_end - 1] == new[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    let (old_mid, new_mid) = (&old[prefix..old_end], &new[prefix..new_end]);
    let (n, m) = (old_mid.len(), new_mid.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if old_mid[i] == new_mid[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if old_mid[i] == new_mid[j] {
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            out.push(MemoryDiffLine {
                kind: MemoryDiffKind::Removed,
                text: old_mid[i].to_string(),
            });
            i += 1;
        } else {
            out.push(MemoryDiffLine {
                kind: MemoryDiffKind::Added,
                text: new_mid[j].to_string(),
            });
            j += 1;
        }
    }
    while i < n {
        out.push(MemoryDiffLine {
            kind: MemoryDiffKind::Removed,
            text: old_mid[i].to_string(),
        });
        i += 1;
    }
    while j < m {
        out.push(MemoryDiffLine {
            kind: MemoryDiffKind::Added,
            text: new_mid[j].to_string(),
        });
        j += 1;
    }
    out
}

pub fn diff_counts(before: &str, after: &str) -> (usize, usize) {
    let changes = diff_changes(before, after);
    let added = changes
        .iter()
        .filter(|line| line.kind == MemoryDiffKind::Added)
        .count();
    (added, changes.len() - added)
}

/// Record a completed tidy-up run: append a snapshot when `MEMORY.md` changed
/// and always advance the last-tidy fingerprint.
pub fn record_tidy_result(
    bots_dir: &Path,
    bot_id: &str,
    before_content: &str,
    after_content: &str,
    fingerprint: &str,
    now_ms: u64,
) -> Result<Option<MemorySnapshot>, String> {
    let mut history = load_history(bots_dir, bot_id);
    let mut recorded = None;
    if before_content != after_content {
        let (added_lines, removed_lines) = diff_counts(before_content, after_content);
        let snapshot = MemorySnapshot {
            id: mt_host::mint_id("mem"),
            created_at: now_ms,
            summary: format!("+{added_lines} / -{removed_lines} lines"),
            before_content: before_content.to_string(),
            after_content: after_content.to_string(),
            added_lines,
            removed_lines,
            undone: false,
        };
        history.snapshots.insert(0, snapshot.clone());
        history.snapshots.truncate(MAX_MEMORY_SNAPSHOTS);
        recorded = Some(snapshot);
    }
    history.last_tidy_fingerprint = Some(fingerprint.to_string());
    history.last_tidy_at = Some(now_ms);
    save_history(bots_dir, bot_id, &history)?;
    Ok(recorded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-memory-history-test-{}-{label}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("MT_USER_DATA_DIR", &dir);
        dir
    }

    #[test]
    fn sidecar_path_is_outside_bot_home_and_rejects_traversal() {
        let dir = temp_dir("path");
        let bots_dir = dir.join("bots");
        let bot_home = bots_dir.join("code-reviewer");
        let path = history_path(&bots_dir, "bot_test1").unwrap();
        assert_eq!(path, bots_dir.join("memory-history").join("bot_test1.json"));
        assert!(!path.starts_with(&bot_home));
        assert!(history_path(&bots_dir, "../escape").is_err());
        assert!(history_path(&bots_dir, "a/b").is_err());
        assert!(history_path(&bots_dir, "").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_counts_and_changes_are_accurate() {
        let before = "alpha\nbeta\ngamma\n";
        let after = "alpha\nBETA\ngamma\ndelta\n";
        let (added, removed) = diff_counts(before, after);
        assert_eq!((added, removed), (2, 1));
        let changes = diff_changes(before, after);
        assert!(changes.iter().any(|l| l.kind == MemoryDiffKind::Removed && l.text == "beta"));
        assert!(changes.iter().any(|l| l.kind == MemoryDiffKind::Added && l.text == "BETA"));
        assert!(changes.iter().any(|l| l.kind == MemoryDiffKind::Added && l.text == "delta"));
        let (added_empty, removed_empty) = diff_counts("", "one\n");
        assert_eq!((added_empty, removed_empty), (1, 0));
    }

    #[test]
    fn snapshot_records_atomic_history_and_truncates_to_20() {
        let dir = temp_dir("truncate");
        let bots_dir = dir.join("bots");
        for i in 0..25u64 {
            let before = format!("line {i}\n");
            let after = format!("line {i}\nnew {i}\n");
            let snap = record_tidy_result(
                &bots_dir,
                "bot1",
                &before,
                &after,
                &format!("fp-{i}"),
                1_000 + i,
            )
            .unwrap()
            .expect("snapshot recorded");
            assert_eq!(snap.added_lines, 1);
            assert_eq!(snap.removed_lines, 0);
            assert_eq!(snap.summary, "+1 / -0 lines");
        }
        let list = list_memory_history(&bots_dir, "bot1").unwrap();
        assert_eq!(list.len(), MAX_MEMORY_SNAPSHOTS);
        assert_eq!(list[0].created_at, 1_024);
        assert_eq!(list[19].created_at, 1_005);
        assert!(!list.iter().any(|s| s.created_at < 1_005));
        let path = history_path(&bots_dir, "bot1").unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        let parsed: MemoryHistoryFile = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.snapshots.len(), 20);
        assert_eq!(parsed.last_tidy_fingerprint.as_deref(), Some("fp-24"));
        let entries: Vec<String> = fs::read_dir(history_dir(&bots_dir))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["bot1.json".to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unchanged_content_still_updates_fingerprint_without_snapshot() {
        let dir = temp_dir("unchanged");
        let bots_dir = dir.join("bots");
        let recorded = record_tidy_result(&bots_dir, "bot1", "same\n", "same\n", "fp-same", 42).unwrap();
        assert!(recorded.is_none());
        let history = load_history(&bots_dir, "bot1");
        assert_eq!(history.last_tidy_fingerprint.as_deref(), Some("fp-same"));
        assert_eq!(history.last_tidy_at, Some(42));
        assert!(history.snapshots.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn serde_backward_compatibility_defaults_missing_fields() {
        let history: MemoryHistoryFile = serde_json::from_str(r#"{"snapshots":[{"id":"s1"}]}"#).unwrap();
        assert_eq!(history.last_tidy_fingerprint, None);
        assert_eq!(history.snapshots.len(), 1);
        let snap = &history.snapshots[0];
        assert_eq!(snap.id, "s1");
        assert_eq!(snap.summary, "");
        assert!(!snap.undone);
        assert_eq!(snap.added_lines, 0);
        assert_eq!(snap.removed_lines, 0);
        let encoded = serde_json::to_string(&MemorySnapshot::default()).unwrap();
        let decoded: MemorySnapshot = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, MemorySnapshot::default());
    }

    #[test]
    fn fingerprint_tracks_memory_files_and_ignores_empty_memory() {
        let dir = temp_dir("fingerprint");
        let home = dir.join("home");
        fs::create_dir_all(home.join("memory")).unwrap();
        assert_eq!(memory_fingerprint(&home), "");
        fs::write(home.join("MEMORY.md"), "# Memory\n\nfact one\n").unwrap();
        let fp1 = memory_fingerprint(&home);
        assert!(!fp1.is_empty());
        fs::write(home.join("MEMORY.md"), "# Memory\n\nfact two\n").unwrap();
        let fp2 = memory_fingerprint(&home);
        assert_ne!(fp1, fp2);
        fs::write(home.join("memory").join("2026-01-01.md"), "daily note\n").unwrap();
        let fp3 = memory_fingerprint(&home);
        assert_ne!(fp2, fp3);
        let _ = fs::remove_dir_all(&dir);
    }
}
