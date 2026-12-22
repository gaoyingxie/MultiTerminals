//! Phase 5 performance guardrails for MultiTerminals Bots (`docs/bots.md`, §3.11.2).
//!
//! Deterministic heavy-load unit tests (no LLM calls, no network, no external fixtures)
//! asserting latency, index-size, transcript-cap, and resilient persistence invariants
//! under a realistic power-user dataset:
//! - 20 Bots
//! - 500 Items
//! - 100 Automation Runs (across 20 Automations)
//! - 5 Bot Groups (80 messages each)

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{json, Value};

use super::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
use super::store::BotStore;
use super::transcript::{
    read_transcript, transcript_path, BotRunTranscriptLine, TranscriptWriter, MAX_TRANSCRIPT_BYTES,
};
use super::types::{
    BotAutomation, BotAutomationRun, BotAutomationsFile, BotItem, BotItemStatus, BotItemsFile,
    BotRecord, BotRegistryFile, BOTS_STORE_VERSION,
};
use super::{now_ms, BotsService};

const HEAVY_BOT_COUNT: usize = 20;
const HEAVY_ITEM_COUNT: usize = 500;
const HEAVY_AUTOMATION_COUNT: usize = 20;
const HEAVY_RUN_COUNT: usize = 100;

/// Relaxed debug-build ceiling (release target in §3.11.2 is < 10 ms).
const SNAPSHOT_DEBUG_BUDGET_MS: f64 = 250.0;
/// `automations.json` must stay compact; full transcripts belong in `runs/<id>.jsonl`.
const AUTOMATIONS_INDEX_MAX_BYTES: u64 = 512 * 1024;
/// Ceiling for reading a 40-line transcript page or a 40-message reverse group page.
const PAGE_READ_BUDGET_MS: f64 = 50.0;
/// Allow one trailing `Truncated` JSONL marker line on top of the 2 MiB payload cap.
const TRANSCRIPT_TRUNCATED_MARKER_SLACK_BYTES: u64 = 512;

static PERF_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct NoopRunner;

impl AutomationRunner for NoopRunner {
    fn execute(&self, _req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        Ok(AutomationExecResult {
            reply_text: "NO_REPLY".to_string(),
            session_id: None,
            activity: Vec::new(),
            has_transcript: false,
        })
    }
}

struct TempGuard {
    path: PathBuf,
}

impl TempGuard {
    fn new(label: &str) -> Self {
        let seq = PERF_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "mt-bots-perf-{label}-{}-{seq}",
            std::process::id(),
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create perf_guard temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn build_heavy_bots(bots_dir: &Path, base_ts: u64) -> Vec<BotRecord> {
    let accents = ["blue", "amber", "green", "purple", "rose", "teal"];
    let agents = ["pi", "claude", "codex"];
    let mut bots = Vec::with_capacity(HEAVY_BOT_COUNT);
    for idx in 0..HEAVY_BOT_COUNT {
        let bot_id = format!("bot-{idx:02}");
        let folder = format!("bot-folder-{idx:02}");
        let home_path = bots_dir.join(&folder);
        fs::create_dir_all(&home_path).expect("create bot home");
        let agent = agents[idx % agents.len()];
        let accent = accents[idx % accents.len()];
        let status = if idx % 7 == 0 { "paused" } else { "active" };
        let session_id = format!("sess-{idx:02}-main");
        // Deserialize via JSON so forward-compatible #[serde(default)] fields added by
        // sibling workstreams never break fixture construction.
        let rec: BotRecord = serde_json::from_value(json!({
            "id": bot_id,
            "name": format!("Perf Bot {idx:02}"),
            "folder": folder,
            "homePath": home_path.to_string_lossy().to_string(),
            "role": format!("Automated engineering specialist #{idx:02}"),
            "avatar": format!("B{idx:02}"),
            "accentColor": accent,
            "status": status,
            "agent": agent,
            "permission": "acceptEdits",
            "linkedProjects": [],
            "sessions": [
                {
                    "id": format!("bs-{idx:02}"),
                    "botId": bot_id,
                    "title": "Main thread",
                    "agent": agent,
                    "sessionId": session_id,
                    "createdAt": base_ts + idx as u64,
                    "updatedAt": base_ts + idx as u64 + 1000,
                    "source": "chat"
                }
            ],
            "activeSessionId": session_id,
            "autoResumeOnLimit": true,
            "createdAt": base_ts + idx as u64,
            "updatedAt": base_ts + idx as u64 + 1000
        }))
        .expect("deserialize fixture BotRecord");
        bots.push(rec);
    }
    bots
}

fn build_heavy_items(bots: &[BotRecord], count: usize, base_ts: u64) -> Vec<BotItem> {
    let statuses = ["planned", "working", "waiting", "needs_you", "done", "canceled"];
    let priorities = ["low", "normal", "high", "urgent"];
    let mut items = Vec::with_capacity(count);
    for idx in 0..count {
        let bot = &bots[idx % bots.len()];
        let status = statuses[idx % statuses.len()];
        let priority = priorities[idx % priorities.len()];
        let question = if status == "needs_you" {
            json!({
                "prompt": format!("Approve migration strategy for item #{idx:03}?"),
                "options": ["Proceed safely", "Defer until next release"]
            })
        } else {
            Value::Null
        };
        let resolved_at = if matches!(status, "done" | "canceled") {
            json!(base_ts + idx as u64 * 100 + 5000)
        } else {
            Value::Null
        };
        let item: BotItem = serde_json::from_value(json!({
            "id": format!("item-{idx:04}"),
            "botId": bot.id,
            "sessionId": bot.active_session_id,
            "title": format!("Audit module #{idx:04} regression surface"),
            "description": format!(
                "Inspect diff, verify invariants, and report concise findings for task #{idx:04}."
            ),
            "status": status,
            "priority": priority,
            "question": question,
            "ownerAnswer": if status == "done" { json!("Approved") } else { Value::Null },
            "artifacts": [format!("reports/item-{idx:04}.md")],
            "updates": [
                {
                    "id": format!("upd-{idx:04}-1"),
                    "author": "bot",
                    "text": format!("Initial triage completed for item #{idx:04}."),
                    "status": status,
                    "createdAt": base_ts + idx as u64 * 100 + 50
                }
            ],
            "createdAt": base_ts + idx as u64 * 100,
            "updatedAt": base_ts + idx as u64 * 100 + 100,
            "resolvedAt": resolved_at,
            "perfFixtureTag": format!("tag-{}", idx % 10)
        }))
        .expect("deserialize fixture BotItem");
        items.push(item);
    }
    items
}

fn build_heavy_automations_and_runs(
    bots: &[BotRecord],
    base_ts: u64,
) -> (Vec<BotAutomation>, Vec<BotAutomationRun>) {
    let mut automations = Vec::with_capacity(HEAVY_AUTOMATION_COUNT);
    for idx in 0..HEAVY_AUTOMATION_COUNT {
        let bot = &bots[idx % bots.len()];
        let auto: BotAutomation = serde_json::from_value(json!({
            "id": format!("auto-{idx:02}"),
            "botId": bot.id,
            "title": format!("Scheduled check #{idx:02}"),
            "prompt": "Check repository status and report actionable anomalies concisely.",
            "kind": if idx % 5 == 0 { "tidy_up" } else { "standard" },
            "enabled": idx % 2 == 0,
            "scheduleKind": "interval",
            "scheduleExpr": "4h",
            "lastRunAt": base_ts + idx as u64 * 1000,
            "nextRunAt": base_ts + 14_400_000 + idx as u64 * 1000,
            "lastStatus": "completed",
            "lastSummary": format!("Checked 12 files for auto #{idx:02}; no blocking issues."),
            "createdAt": base_ts,
            "updatedAt": base_ts + idx as u64 * 1000
        }))
        .expect("deserialize fixture BotAutomation");
        automations.push(auto);
    }

    let run_statuses = ["completed", "quiet", "failed", "skipped"];
    let triggers = ["schedule", "manual", "catchup"];
    let mut runs = Vec::with_capacity(HEAVY_RUN_COUNT);
    for idx in 0..HEAVY_RUN_COUNT {
        let auto = &automations[idx % automations.len()];
        let status = run_statuses[idx % run_statuses.len()];
        let trigger = triggers[idx % triggers.len()];
        let activity: Vec<String> = (0..6)
            .map(|step| format!("step-{step}: read src/module_{step}.rs (ok)"))
            .collect();
        let run: BotAutomationRun = serde_json::from_value(json!({
            "id": format!("run-{idx:04}"),
            "automationId": auto.id,
            "botId": auto.bot_id,
            "trigger": trigger,
            "status": status,
            "startedAt": base_ts + idx as u64 * 60_000,
            "finishedAt": base_ts + idx as u64 * 60_000 + 2400,
            "durationMs": 2400,
            "summary": format!(
                "Run #{idx:04} finished ({status}): verified index invariants and logged findings."
            ),
            "error": if status == "failed" { json!("transient timeout") } else { Value::Null },
            "sessionId": format!("run-sess-{idx:04}"),
            "attempts": 1,
            "activity": activity
        }))
        .expect("deserialize fixture BotAutomationRun");
        runs.push(run);
    }

    (automations, runs)
}


fn collect_temp_and_quarantine_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_temp_and_quarantine_files(&path, out);
        } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.ends_with(".tmp") || name.contains(".tmp.") || name.contains(".bad-") {
                out.push(path);
            }
        }
    }
}

#[test]
fn snapshot_latency_and_automations_index_size_guard() {
    let temp = TempGuard::new("snapshot");
    let store = BotStore::new(temp.path());
    let base_ts = now_ms().saturating_sub(86_400_000);

    let bots = build_heavy_bots(store.bots_dir(), base_ts);
    let items = build_heavy_items(&bots, HEAVY_ITEM_COUNT, base_ts);
    let (automations, runs) = build_heavy_automations_and_runs(&bots, base_ts);

    store
        .save_registry(&BotRegistryFile {
            version: BOTS_STORE_VERSION,
            bots,
            preserved_bots: Vec::new(),
            extra: serde_json::Map::new(),
        })
        .expect("save heavy registry");
    store
        .save_items(&BotItemsFile {
            version: BOTS_STORE_VERSION,
            items,
            preserved_items: Vec::new(),
            extra: serde_json::Map::new(),
        })
        .expect("save heavy items");
    store
        .save_automations(&BotAutomationsFile {
            version: BOTS_STORE_VERSION,
            automations,
            runs,
            preserved_automations: Vec::new(),
            preserved_runs: Vec::new(),
            extra: serde_json::Map::new(),
        })
        .expect("save heavy automations");


    // Guard 1a: `automations.json` must remain well below 512 KiB so full transcripts
    // never bleed back into the hot snapshot index.
    let automations_bytes = fs::metadata(store.automations_path())
        .expect("stat automations.json")
        .len();
    eprintln!(
        "[perf_guard] automations.json size = {:.1} KiB ({automations_bytes} B; budget < 512 KiB)",
        automations_bytes as f64 / 1024.0
    );
    assert!(
        automations_bytes < AUTOMATIONS_INDEX_MAX_BYTES,
        "automations.json grew to {automations_bytes} bytes (budget < {AUTOMATIONS_INDEX_MAX_BYTES} bytes)"
    );

    // Guard 1b: cold-load BotsService from disk and measure single `snapshot()` latency.
    let svc = BotsService::new_for_test(temp.path().to_path_buf(), Arc::new(NoopRunner));

    let start = Instant::now();
    let snap = svc.snapshot();
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    let expected_needs_you = (0..HEAVY_ITEM_COUNT).filter(|i| i % 6 == 3).count();
    assert_eq!(snap.bots.len(), HEAVY_BOT_COUNT);
    assert_eq!(snap.items.len(), HEAVY_ITEM_COUNT);
    assert_eq!(snap.automations.len(), HEAVY_AUTOMATION_COUNT);
    assert_eq!(snap.runs.len(), HEAVY_RUN_COUNT);
    assert_eq!(snap.needs_you_count, expected_needs_you);

    eprintln!(
        "[perf_guard] BotsService::snapshot() = {elapsed_ms:.2} ms (debug budget < {SNAPSHOT_DEBUG_BUDGET_MS:.0} ms)"
    );
    assert!(
        elapsed_ms < SNAPSHOT_DEBUG_BUDGET_MS,
        "BotsService::snapshot() took {elapsed_ms:.2} ms (debug budget < {SNAPSHOT_DEBUG_BUDGET_MS:.0} ms)"
    );
}

#[test]
fn transcript_2mb_cap_and_paged_read_latency_guard() {
    let temp = TempGuard::new("transcript");
    let bot_home = temp.path().join("bots").join("bot-transcript-perf");
    fs::create_dir_all(&bot_home).expect("create bot home");
    let run_id = "run-perf-2mb-cap";
    let base_ts = now_ms();

    let mut writer = TranscriptWriter::open(&bot_home, run_id).expect("open transcript writer");
    // ~4 KiB payload per line mirrors realistic assistant/tool chunks (~500 lines hit 2 MiB)
    // and keeps per-line JSONL parsing realistic under debug builds.
    let payload = "x".repeat(4096);
    let mut accepted = 0usize;
    let mut dropped = 0usize;

    for seq in 0..1200u64 {
        let line = if seq % 3 == 0 {
            BotRunTranscriptLine::ToolCall {
                ts: base_ts + seq,
                tool: "read".to_string(),
                input: Some(format!("file_{seq:04}.rs :: {payload}")),
            }
        } else {
            BotRunTranscriptLine::Assistant {
                ts: base_ts + seq,
                text: format!("chunk-{seq:04}: {payload}"),
            }
        };
        if writer.append(&line) {
            accepted += 1;
        } else {
            dropped += 1;
        }
    }

    assert!(writer.is_truncated(), "writer must trip the 2 MiB guardrail");
    assert!(accepted > 400, "expected >400 lines before cap, got {accepted}");
    assert!(dropped > 500, "expected subsequent writes to be dropped, got {dropped}");

    let path = transcript_path(&bot_home, run_id).expect("resolve transcript path");
    let size_after_cap = fs::metadata(&path).expect("stat transcript").len();

    // Additional writes after truncation must be strict no-ops (0 bytes added).
    for extra_seq in 0..200u64 {
        let ok = writer.append(&BotRunTranscriptLine::Assistant {
            ts: base_ts + 10_000 + extra_seq,
            text: payload.clone(),
        });
        assert!(!ok, "writes after truncation must return false");
    }
    let size_after_extra = fs::metadata(&path).expect("stat transcript after extra").len();
    assert_eq!(
        size_after_cap, size_after_extra,
        "transcript file must not grow after reaching the 2 MiB cap"
    );

    let max_allowed = MAX_TRANSCRIPT_BYTES as u64 + TRANSCRIPT_TRUNCATED_MARKER_SLACK_BYTES;
    eprintln!(
        "[perf_guard] transcript capped size = {:.2} MiB ({size_after_cap} B; cap = {MAX_TRANSCRIPT_BYTES} B + marker slack)",
        size_after_cap as f64 / (1024.0 * 1024.0)
    );
    assert!(
        size_after_cap <= max_allowed,
        "transcript size {size_after_cap} exceeded 2 MiB cap + marker slack ({max_allowed})"
    );

    // Paged read of 40 lines must stay fast (< 50 ms).
    let read_start = Instant::now();
    let page = read_transcript(&bot_home, run_id, 0, 40).expect("read transcript page");
    let read_ms = read_start.elapsed().as_secs_f64() * 1000.0;

    assert_eq!(page.lines.len(), 40);
    assert!(page.truncated, "page must report truncated=true");
    assert_eq!(page.total, accepted + 1, "total lines = accepted + 1 truncated marker");

    eprintln!(
        "[perf_guard] transcript::read_transcript(offset=0, limit=40) = {read_ms:.2} ms (budget < {PAGE_READ_BUDGET_MS:.0} ms)"
    );
    assert!(
        read_ms < PAGE_READ_BUDGET_MS,
        "transcript paged read took {read_ms:.2} ms (budget < {PAGE_READ_BUDGET_MS:.0} ms)"
    );
}


#[test]
fn items_500_bulk_persist_resilient_reload_and_no_tmp_residue_guard() {
    let temp = TempGuard::new("items-persist");
    let store = BotStore::new(temp.path());
    let base_ts = now_ms();
    let bots = build_heavy_bots(store.bots_dir(), base_ts);
    let items = build_heavy_items(&bots, HEAVY_ITEM_COUNT, base_ts);

    let future_unknown_item = json!({
        "id": "item-future-9999",
        "botId": "bot-00",
        "title": "Future schema record",
        "status": "unknown_future_enum_variant",
        "priority": "normal",
        "createdAt": base_ts,
        "updatedAt": base_ts
    });
    let mut top_extra = serde_json::Map::new();
    top_extra.insert("futureFeatureFlag".to_string(), json!(true));

    // Persist 500 items + 1 preserved future record + top-level extra metadata, then overwrite
    // once to exercise atomic tmp+rename replacement under bulk payload.
    let file_v1 = BotItemsFile {
        version: BOTS_STORE_VERSION,
        items: items.clone(),
        preserved_items: vec![future_unknown_item.clone()],
        extra: top_extra.clone(),
    };
    store.save_items(&file_v1).expect("first bulk save_items");
    store.save_items(&file_v1).expect("second bulk save_items");

    // Resilient reload must return all 500 valid items intact AND preserve the future record
    // instead of quarantining `items.json`.
    let reloaded = store.load_items();
    assert_eq!(reloaded.items.len(), HEAVY_ITEM_COUNT);
    assert_eq!(reloaded.preserved_items.len(), 1);
    assert_eq!(reloaded.preserved_items[0], future_unknown_item);
    assert_eq!(reloaded.extra.get("futureFeatureFlag"), Some(&json!(true)));
    assert_eq!(reloaded.items, items);

    // Round-trip save after resilient reload must stay lossless.
    store.save_items(&reloaded).expect("round-trip save_items");
    let reloaded_again = store.load_items();
    assert_eq!(reloaded_again.items.len(), HEAVY_ITEM_COUNT);
    assert_eq!(reloaded_again.preserved_items, vec![future_unknown_item]);
    assert_eq!(
        reloaded_again
            .items
            .iter()
            .filter(|i| i.status == BotItemStatus::NeedsYou)
            .count(),
        (0..HEAVY_ITEM_COUNT).filter(|i| i % 6 == 3).count()
    );

    // Assert zero `.tmp` residue and zero `.bad-*` quarantine files anywhere under temp data_dir.
    let mut residue = Vec::new();
    collect_temp_and_quarantine_files(temp.path(), &mut residue);
    assert!(
        residue.is_empty(),
        "unexpected temporary or quarantine files left behind: {residue:?}"
    );
}
