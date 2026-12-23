//! Streaming JSONL transcript storage for headless Bot runs (`<bot_home>/runs/<run_id>.jsonl`).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use mt_host::log::log;
use serde::{Deserialize, Serialize};

use super::store::is_reserved_windows_name;

pub const MAX_TRANSCRIPT_BYTES: usize = 2 * 1024 * 1024;
const RUNS_DIR_NAME: &str = "runs";
const TRANSCRIPT_EXT: &str = ".jsonl";
const MAX_RUN_ID_LEN: usize = 128;

fn is_zero_u64(v: &u64) -> bool { *v == 0 }

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotRunTranscriptLine {
    Prompt { #[serde(default)] ts: u64, text: String },
    ToolCall { #[serde(default)] ts: u64, tool: String, #[serde(default, skip_serializing_if = "Option::is_none")] input: Option<String> },
    PolicyDenied { #[serde(default)] ts: u64, tool: String, reason: String },
    Assistant { #[serde(default)] ts: u64, text: String },
    Error { #[serde(default)] ts: u64, message: String },
    Usage {
        #[serde(default)] ts: u64,
        #[serde(rename = "inputTokens", default)] input_tokens: u64,
        #[serde(rename = "outputTokens", default)] output_tokens: u64,
        #[serde(rename = "cacheTokens", default, skip_serializing_if = "is_zero_u64")] cache_tokens: u64,
        #[serde(rename = "costUsd", default, skip_serializing_if = "Option::is_none")] cost_usd: Option<f64>,
    },
    Truncated {
        #[serde(default)] ts: u64,
        #[serde(rename = "maxBytes", default, skip_serializing_if = "Option::is_none")] max_bytes: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")] reason: Option<String>,
    },
}

impl BotRunTranscriptLine {
    pub fn ts(&self) -> u64 {
        match self {
            Self::Prompt { ts, .. } | Self::ToolCall { ts, .. } | Self::PolicyDenied { ts, .. }
            | Self::Assistant { ts, .. } | Self::Error { ts, .. } | Self::Usage { ts, .. }
            | Self::Truncated { ts, .. } => *ts,
        }
    }

    pub fn is_truncated(&self) -> bool { matches!(self, Self::Truncated { .. }) }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotRunTranscriptPage {
    pub lines: Vec<BotRunTranscriptLine>,
    pub total: usize,
    pub truncated: bool,
}

pub fn validate_run_id(run_id: &str) -> Result<(), String> {
    if run_id.is_empty() { return Err("run_id must not be empty".into()); }
    if run_id.len() > MAX_RUN_ID_LEN { return Err(format!("run_id exceeds {MAX_RUN_ID_LEN} characters")); }
    if run_id.contains('/') || run_id.contains('\\') || run_id.contains("..") {
        return Err("run_id contains forbidden path characters".into());
    }
    if run_id.starts_with('.') || run_id.ends_with('.') {
        return Err("run_id must not start or end with '.'".into());
    }
    if !run_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        return Err("run_id may only contain ASCII letters, digits, '-', '_', and '.'".into());
    }
    let stem = run_id.split('.').next().unwrap_or(run_id);
    if is_reserved_windows_name(stem) {
        return Err(format!("run_id '{run_id}' uses a reserved Windows device name"));
    }
    Ok(())
}

pub fn transcript_path(bot_home: &Path, run_id: &str) -> Result<PathBuf, String> {
    validate_run_id(run_id)?;
    Ok(bot_home.join(RUNS_DIR_NAME).join(format!("{run_id}{TRANSCRIPT_EXT}")))
}

pub struct TranscriptWriter {
    path: PathBuf,
    file: File,
    max_bytes: usize,
    written_bytes: usize,
    truncated: bool,
}

impl TranscriptWriter {
    pub fn open(bot_home: &Path, run_id: &str) -> Result<Self, String> {
        Self::open_with_limit(bot_home, run_id, MAX_TRANSCRIPT_BYTES)
    }

    pub fn open_with_limit(bot_home: &Path, run_id: &str, max_bytes: usize) -> Result<Self, String> {
        let path = transcript_path(bot_home, run_id)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create runs directory '{}': {e}", parent.display()))?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)
            .map_err(|e| format!("failed to open transcript '{}': {e}", path.display()))?;
        let written_bytes = file.metadata().map(|m| usize::try_from(m.len()).unwrap_or(usize::MAX)).unwrap_or(0);
        Ok(Self { path, file, max_bytes, written_bytes, truncated: false })
    }

    pub fn append(&mut self, line: &BotRunTranscriptLine) -> bool {
        if self.truncated {
            return false;
        }
        let Some(encoded) = self.encode_line(line, "transcript") else { return false };
        if self.written_bytes.saturating_add(encoded.len()) > self.max_bytes {
            self.write_truncated_marker();
            return false;
        }
        if !self.write_bytes(&encoded, "transcript") {
            return false;
        }
        if line.is_truncated() {
            self.truncated = true;
        }
        true
    }

    #[cfg(test)]
    pub fn bytes_written(&self) -> usize { self.written_bytes }
    pub fn is_truncated(&self) -> bool { self.truncated }
    pub fn path(&self) -> &Path { &self.path }

    fn encode_line(&self, line: &BotRunTranscriptLine, label: &str) -> Option<Vec<u8>> {
        match serde_json::to_vec(line) {
            Ok(mut bytes) => { bytes.push(b'\n'); Some(bytes) }
            Err(e) => { log("bots", &format!("{label} serialize failed for '{}'", self.path.display()), Some(&e.to_string())); None }
        }
    }

    fn write_bytes(&mut self, bytes: &[u8], label: &str) -> bool {
        if let Err(e) = self.file.write_all(bytes).and_then(|()| self.file.flush()) {
            log("bots", &format!("{label} write failed for '{}'", self.path.display()), Some(&e.to_string()));
            return false;
        }
        self.written_bytes = self.written_bytes.saturating_add(bytes.len());
        true
    }

    fn write_truncated_marker(&mut self) {
        self.truncated = true;
        let marker = BotRunTranscriptLine::Truncated {
            ts: super::now_ms(),
            max_bytes: Some(self.max_bytes),
            reason: Some(format!("Transcript exceeded {} byte limit", self.max_bytes)),
        };
        if let Some(bytes) = self.encode_line(&marker, "transcript truncated marker") {
            self.write_bytes(&bytes, "transcript truncated marker");
        }
    }
}

pub fn has_transcript(bot_home: &Path, run_id: &str) -> bool {
    transcript_path(bot_home, run_id)
        .ok()
        .and_then(|p| fs::symlink_metadata(&p).ok())
        .is_some_and(|m| m.is_file())
}

pub fn read_transcript(bot_home: &Path, run_id: &str, offset: usize, limit: usize) -> Result<BotRunTranscriptPage, String> {
    let path = transcript_path(bot_home, run_id)?;
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BotRunTranscriptPage { lines: Vec::new(), total: 0, truncated: false });
        }
        Err(e) => return Err(format!("failed to open transcript '{}': {e}", path.display())),
    };
    let (mut reader, mut raw, mut lines) = (BufReader::new(file), Vec::new(), Vec::new());
    let (mut total, mut truncated, mut corrupt_lines, end) = (0usize, false, 0usize, offset.saturating_add(limit));
    loop {
        raw.clear();
        if reader.read_until(b'\n', &mut raw).map_err(|e| format!("failed to read transcript '{}': {e}", path.display()))? == 0 {
            break;
        }
        let Ok(text) = std::str::from_utf8(&raw) else { corrupt_lines += 1; continue };
        let trimmed = text.trim();
        if trimmed.is_empty() { continue; }
        match serde_json::from_str::<BotRunTranscriptLine>(trimmed) {
            Ok(parsed) => {
                truncated |= parsed.is_truncated();
                if total >= offset && total < end { lines.push(parsed); }
                total += 1;
            }
            Err(_) => corrupt_lines += 1,
        }
    }
    if corrupt_lines > 0 {
        log("bots", &format!("skipped {corrupt_lines} corrupt line(s) while reading transcript '{}'", path.display()), None);
    }
    Ok(BotRunTranscriptPage { lines, total, truncated })
}

#[cfg(test)]
pub fn delete_transcript(bot_home: &Path, run_id: &str) -> Result<bool, String> {
    let path = transcript_path(bot_home, run_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("failed to delete transcript '{}': {e}", path.display())),
    }
}

pub fn prune_orphan_transcripts(bot_home: &Path, valid_run_ids: &HashSet<String>) -> usize {
    let Ok(entries) = fs::read_dir(bot_home.join(RUNS_DIR_NAME)) else { return 0 };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) { continue; }
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(TRANSCRIPT_EXT)) else { continue };
        if !valid_run_ids.contains(stem) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            let path = std::env::temp_dir().join(format!("mt-transcript-test-{label}-{pid}-{id}"));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn write_and_paginated_read_roundtrip_all_variants() {
        let tmp = TempDir::new("roundtrip");
        let run_id = "run_2026_001";
        assert!(!has_transcript(&tmp.path, run_id));

        let events = vec![
            BotRunTranscriptLine::Prompt {
                ts: 1_000,
                text: "Check CI failures".into(),
            },
            BotRunTranscriptLine::ToolCall {
                ts: 1_010,
                tool: "Bash".into(),
                input: Some("git status --short".into()),
            },
            BotRunTranscriptLine::PolicyDenied {
                ts: 1_020,
                tool: "Edit".into(),
                reason: "Look around runs are read-only".into(),
            },
            BotRunTranscriptLine::Assistant {
                ts: 1_030,
                text: "Found one flaky test.".into(),
            },
            BotRunTranscriptLine::Error {
                ts: 1_040,
                message: "Transient network hiccup".into(),
            },
            BotRunTranscriptLine::Usage {
                ts: 1_050,
                input_tokens: 1200,
                output_tokens: 340,
                cache_tokens: 0,
                cost_usd: Some(0.012),
            },
        ];

        let mut writer = TranscriptWriter::open(&tmp.path, run_id).expect("open writer");
        for ev in &events {
            assert!(writer.append(ev));
        }
        assert!(!writer.is_truncated());
        assert!(writer.bytes_written() > 0);
        assert!(has_transcript(&tmp.path, run_id));

        // Page 1: offset 0, limit 2
        let p1 = read_transcript(&tmp.path, run_id, 0, 2).expect("read p1");
        assert_eq!(p1.total, 6);
        assert!(!p1.truncated);
        assert_eq!(p1.lines, events[0..2]);

        // Page 2: offset 2, limit 3
        let p2 = read_transcript(&tmp.path, run_id, 2, 3).expect("read p2");
        assert_eq!(p2.total, 6);
        assert!(!p2.truncated);
        assert_eq!(p2.lines, events[2..5]);

        // Page 3: offset 5, limit 10 (clamped at end)
        let p3 = read_transcript(&tmp.path, run_id, 5, 10).expect("read p3");
        assert_eq!(p3.total, 6);
        assert_eq!(p3.lines, events[5..6]);

        // Out-of-range offset returns empty slice with accurate total
        let p4 = read_transcript(&tmp.path, run_id, 99, 10).expect("read p4");
        assert_eq!(p4.total, 6);
        assert!(p4.lines.is_empty());

        // Verify exact snake_case tag + camelCase usage field serialization
        let raw = fs::read_to_string(writer.path()).expect("read raw jsonl");
        assert!(raw.contains("\"kind\":\"tool_call\""));
        assert!(raw.contains("\"kind\":\"policy_denied\""));
        assert!(raw.contains("\"inputTokens\":1200"));
        assert!(raw.contains("\"outputTokens\":340"));
        assert!(raw.contains("\"costUsd\":0.012"));
    }

    #[test]
    fn corrupt_lines_and_invalid_utf8_are_skipped_without_failing() {
        let tmp = TempDir::new("corrupt");
        let run_id = "run-corrupt";
        let path = transcript_path(&tmp.path, run_id).expect("path");
        fs::create_dir_all(path.parent().unwrap()).expect("mkdir");

        let mut raw = Vec::new();
        raw.extend_from_slice(br#"{"kind":"prompt","ts":1,"text":"hello"}"#);
        raw.push(b'\n');
        raw.extend_from_slice(b"{not valid json\n");
        raw.extend_from_slice(&[0xff, 0xfe, b'{', b'}', b'\n']); // invalid UTF-8
        raw.extend_from_slice(br#"{"kind":"unknown_future_event","ts":2}"#);
        raw.push(b'\n');
        raw.extend_from_slice(b"\n   \n");
        raw.extend_from_slice(br#"{"kind":"assistant","ts":3,"text":"still readable"}"#);
        raw.push(b'\n');
        raw.extend_from_slice(br#"{"kind":"truncated"}"#); // minimal truncated line without ts
        raw.push(b'\n');
        fs::write(&path, raw).expect("write fixture");

        let page = read_transcript(&tmp.path, run_id, 0, 20).expect("read tolerant");
        assert_eq!(page.total, 3);
        assert!(page.truncated);
        assert_eq!(
            page.lines[0],
            BotRunTranscriptLine::Prompt {
                ts: 1,
                text: "hello".into(),
            }
        );
        assert_eq!(
            page.lines[1],
            BotRunTranscriptLine::Assistant {
                ts: 3,
                text: "still readable".into(),
            }
        );
        assert!(page.lines[2].is_truncated());
        assert_eq!(page.lines[2].ts(), 0);
    }

    #[test]
    fn hard_cap_at_two_megabytes_writes_truncated_marker_and_drops_further_events() {
        let tmp = TempDir::new("cap-2mb");
        let run_id = "run-big";
        let mut writer = TranscriptWriter::open(&tmp.path, run_id).expect("open");

        // Each line is ~64 KiB; 40 lines (~2.5 MiB) must trigger the 2 MiB hard guardrail.
        let payload = "a".repeat(64 * 1024);
        let mut accepted = 0usize;
        for i in 0..40u64 {
            let ok = writer.append(&BotRunTranscriptLine::Assistant {
                ts: i,
                text: payload.clone(),
            });
            if ok {
                accepted += 1;
            }
        }

        assert!(writer.is_truncated());
        assert!(accepted > 0 && accepted < 40, "accepted={accepted}");
        let bytes_after_cap = writer.bytes_written();
        // File size is bounded by MAX_TRANSCRIPT_BYTES + the single small truncated marker line.
        assert!(
            bytes_after_cap <= MAX_TRANSCRIPT_BYTES + 512,
            "bytes_after_cap={bytes_after_cap}"
        );

        // Subsequent writes are silently dropped without growing the file.
        for i in 100..110u64 {
            assert!(!writer.append(&BotRunTranscriptLine::Error {
                ts: i,
                message: "should be dropped".into(),
            }));
        }
        assert_eq!(writer.bytes_written(), bytes_after_cap);

        let page = read_transcript(&tmp.path, run_id, 0, 100).expect("read");
        assert!(page.truncated);
        assert_eq!(page.total, accepted + 1);
        assert!(page.lines.last().unwrap().is_truncated());
        match page.lines.last().unwrap() {
            BotRunTranscriptLine::Truncated { max_bytes, .. } => {
                assert_eq!(*max_bytes, Some(MAX_TRANSCRIPT_BYTES));
            }
            other => panic!("expected Truncated marker, got {other:?}"),
        }
    }

    #[test]
    fn path_traversal_and_invalid_run_ids_are_rejected() {
        let tmp = TempDir::new("traversal");
        let bad_ids = [
            "",
            ".",
            "..",
            "../secret",
            "..\\secret",
            "sub/run",
            "sub\\run",
            "a..b",
            ".hidden",
            "trailing.",
            "run id with spaces",
            "run:colon",
            "CON",
            "nul.1",
            "aux",
        ];

        for bad in bad_ids {
            assert!(
                validate_run_id(bad).is_err(),
                "expected invalid run_id to be rejected: {bad:?}"
            );
            assert!(TranscriptWriter::open(&tmp.path, bad).is_err());
            assert!(read_transcript(&tmp.path, bad, 0, 10).is_err());
            assert!(delete_transcript(&tmp.path, bad).is_err());
            assert!(!has_transcript(&tmp.path, bad));
        }

        // Valid ids still pass
        for good in ["run-1", "run_abc.01", "A123-xyz"] {
            assert!(validate_run_id(good).is_ok(), "should accept {good:?}");
        }
    }

    #[test]
    fn delete_and_prune_orphan_transcripts_only_removes_orphan_jsonl_files() {
        let tmp = TempDir::new("prune");

        for id in ["run-keep-1", "run-keep-2", "run-orphan-1", "run-orphan-2"] {
            let mut w = TranscriptWriter::open(&tmp.path, id).expect("open");
            assert!(w.append(&BotRunTranscriptLine::Prompt {
                ts: 1,
                text: id.into(),
            }));
        }

        // Put non-jsonl files and a subdirectory inside runs/ to verify prune leaves them alone.
        let runs_dir = tmp.path.join(RUNS_DIR_NAME);
        let readme = runs_dir.join("README.txt");
        let nested_dir = runs_dir.join("nested.jsonl");
        fs::write(&readme, "keep me").expect("write txt");
        fs::create_dir_all(&nested_dir).expect("mkdir nested");

        let valid: HashSet<String> = ["run-keep-1", "run-keep-2"]
            .into_iter()
            .map(String::from)
            .collect();
        let removed = prune_orphan_transcripts(&tmp.path, &valid);
        assert_eq!(removed, 2);

        assert!(has_transcript(&tmp.path, "run-keep-1"));
        assert!(has_transcript(&tmp.path, "run-keep-2"));
        assert!(!has_transcript(&tmp.path, "run-orphan-1"));
        assert!(!has_transcript(&tmp.path, "run-orphan-2"));
        assert!(readme.is_file());
        assert!(nested_dir.is_dir());

        // Direct delete removes existing file and returns false when already absent.
        assert!(delete_transcript(&tmp.path, "run-keep-1").expect("delete"));
        assert!(!delete_transcript(&tmp.path, "run-keep-1").expect("delete missing"));
        assert!(!has_transcript(&tmp.path, "run-keep-1"));

        // Reading a missing valid run_id yields an empty page.
        let missing = read_transcript(&tmp.path, "run-keep-1", 0, 10).expect("read missing");
        assert!(missing.lines.is_empty());
        assert_eq!(missing.total, 0);
        assert!(!missing.truncated);
    }
}
