//! Restart recovery: interrupted runs, orphaned `working` items, and delivery queue flushing.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use mt_host::host_spi::{HostLiveWork, HostSessionState, HostWorkerRecord, HostWorkerStatus};
use mt_host::lock::LockOrRecover;
use mt_host::log::log;
use mt_host::mint_id;

use crate::delivery_queue::BotDeliveryKind;
use crate::types::{
    BotAutomationRunStatus, BotItem, BotItemAuthor, BotItemLinkKind, BotItemStatus, BotItemUpdate,
    BotRecord, BotSessionRecord, BotStatus, BotWakeEvent,
};
use crate::BotsService;

pub const INTERRUPTED_RUN_ERROR: &str = "MultiTerminals restarted before this run's result was recorded.";
pub const INTERRUPTED_RUN_NOTE: &str = "Automation run interrupted: MultiTerminals restarted before this run's result was recorded.";
pub const ORPHAN_NOTE: &str = "In progress with nothing running for it: the turn that was working on this item ended without recording a result (app restart or killed turn). Recovery wake sent to the bot.";
pub const ORPHAN_GRACE_MS: u64 = 5 * 60 * 1000;
pub const ORPHAN_RETRY_MS: u64 = 30 * 60 * 1000;
pub const RECOVERY_SWEEP_INTERVAL_SECS: u64 = 60;
pub const MAX_ORPHAN_WAKES_PER_SWEEP: usize = 3;

#[derive(Debug, Default)]
pub(crate) struct LiveWork {
    pub live_run_item_ids: HashSet<String>,
    pub live_worker_item_ids: HashSet<String>,
    pub queued_item_ids: HashSet<String>,
}

pub(crate) fn is_orphaned_working_item(item: &BotItem, live: &LiveWork, session_busy: bool, now: u64) -> bool {
    item.status == BotItemStatus::Working
        && now.saturating_sub(item.updated_at) >= ORPHAN_GRACE_MS
        && !session_busy
        && !live.live_run_item_ids.contains(&item.id)
        && !live.live_worker_item_ids.contains(&item.id)
        && !live.queued_item_ids.contains(&item.id)
        && !item.updates.iter().rev().any(|u| u.text == ORPHAN_NOTE && now.saturating_sub(u.created_at) < ORPHAN_RETRY_MS)
}

fn item_has_active_task_worker(
    item: &BotItem,
    bots: &[BotRecord],
    workers: &[HostWorkerRecord],
) -> bool {
    let worker_status = |wid: &str| workers.iter().find(|w| w.id == wid).map(|w| w.status);

    // 1. Live orchestration worker bound directly via `bot_item_id`.
    if workers.iter().any(|w| {
        w.status.is_active()
            && w.bot_item_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|id| id == item.id)
    }) {
        return true;
    }

    let bot = bots.iter().find(|b| b.id == item.bot_id);
    // `workers` is an authoritative snapshot from a confirmed-ready backend: a worker id
    // that is absent from it is dead/cleaned, NOT a reason to treat the session as live.
    let session_is_live = |s: &BotSessionRecord| -> bool {
        if s.archived || !s.is_active_task() {
            return false;
        }
        match s.worker_id.as_deref() {
            Some(wid) => worker_status(wid).is_some_and(|status| status.is_active()),
            None => false,
        }
    };

    // 2. Worker explicitly linked on `item.links` (`BotItemLinkKind::Worker`).
    if item.links.iter().any(|link| {
        if link.kind != BotItemLinkKind::Worker {
            return false;
        }
        let wid = link.r#ref.trim();
        if wid.is_empty() {
            return false;
        }
        if let Some(status) = worker_status(wid) {
            return status.is_active();
        }
        bot.is_some_and(|b| {
            b.sessions
                .iter()
                .any(|s| s.worker_id.as_deref() == Some(wid) && session_is_live(s))
        })
    }) {
        return true;
    }

    // 3. Item directly assigned to an active Task session (`item.session_id`).
    item.session_id
        .as_deref()
        .map(str::trim)
        .filter(|sid| !sid.is_empty())
        .is_some_and(|sid| {
            bot.is_some_and(|b| {
                b.sessions.iter().any(|s| {
                    (s.id == sid
                        || s.session_id == sid
                        || s.worker_id.as_deref() == Some(sid))
                        && session_is_live(s)
                })
            })
        })
}

pub(crate) fn orphan_wake_prompt(item: &BotItem) -> String {
    format!(
        "[MultiTerminals recovery: item \"{}\" (id: {}) is In progress but nothing is running for it]\nThe turn that was working on this item ended without recording a result (the app restarted or the turn was killed).\nDo one of these now: continue the work and update the item, set it to Waiting with what wakes you, or raise it to the owner with `mt-bot item ask`.",
        item.title, item.id
    )
}

fn note_update(text: &str, now: u64) -> BotItemUpdate {
    BotItemUpdate {
        id: mint_id("upd"), author: BotItemAuthor::System, text: text.into(),
        status: None, created_at: now, attachments: Vec::new(),
    }
}

impl BotsService {
    pub fn recover_after_restart(&self, now: u64) -> usize {
        self.try_recover_after_restart(now).unwrap_or(0)
    }

    /// Returns `None` (nothing mutated) when the orchestration worker backend is not
    /// confirmed ready yet, so an empty fallback list is never treated as "all workers died".
    pub(crate) fn try_recover_after_restart(&self, now: u64) -> Option<usize> {
        self.recover_with_worker_query(now, |svc| svc.query_authoritative_workers())
    }

    pub(crate) fn recover_with_worker_query<Q>(&self, now: u64, query: Q) -> Option<usize>
    where
        Q: Fn(&Self) -> Option<(Vec<HostWorkerRecord>, HostLiveWork)>,
    {
        let (workers, live) = query(self)?;
        Some(self.recover_after_restart_with_live_work(now, &workers, &live))
    }

    pub(crate) fn query_authoritative_workers(&self) -> Option<(Vec<HostWorkerRecord>, HostLiveWork)> {
        // `chat::init_backend` registers `worker_host` immediately before `step_session_host`.
        if self.is_test_instance || mt_host::host_spi::step_session_host().is_none() {
            return None;
        }
        // Preferred: query the agent host directly over NDJSON. Its `orch` replies carry
        // explicit ok/error flags (unlike `list_workers(None)` which swallows remote errors into `[]`).
        for _ in 0..2 {
            match probe_agent_host_registry(&self.data_dir) {
                Ok(Some(pair)) => return Some(pair),
                Ok(None) => break, // no usable agent-host discovery file (local mode)
                Err(_) => continue,
            }
        }
        // Local HTTP control plane confirmed alive (and worker_host hook registered).
        if http_health_ok(&self.http_url, &self.http_token) {
            let workers = mt_host::host_spi::list_workers(None);
            let live = mt_host::host_spi::live_work();
            // Cross-check: if `live_work` reports live worker ids missing from `workers`,
            // the worker list was an incomplete/fallback snapshot — treat as unknown.
            let has_all_live = live.worker_ids.iter().all(|id| workers.iter().any(|w| &w.id == id));
            if has_all_live {
                return Some((workers, live));
            }
        }
        None
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn recover_after_restart_with_workers(&self, now: u64, workers: &[HostWorkerRecord]) -> usize {
        self.recover_after_restart_with_live_work(now, workers, &mt_host::host_spi::HostLiveWork::default())
    }

    pub(crate) fn recover_after_restart_with_live_work(
        &self,
        now: u64,
        workers: &[HostWorkerRecord],
        live_work: &mt_host::host_spi::HostLiveWork,
    ) -> usize {
        let mut active_worker_ids: HashSet<&str> = workers
            .iter()
            .filter(|w| w.status.is_active())
            .map(|w| w.id.as_str())
            .collect();
        active_worker_ids.extend(live_work.worker_ids.iter().map(String::as_str));
        let live_run_ids: HashSet<&str> =
            live_work.automation_run_ids.iter().map(String::as_str).collect();
        let (settled_runs, settled_tasks, notified_items) = {
            let mut inner = self.inner.lock_or_recover();
            let (mut settled_runs, mut item_ids, mut auto_ids) = (0usize, Vec::new(), Vec::new());
            for run in inner
                .runs
                .iter_mut()
                .filter(|r| r.status == BotAutomationRunStatus::Running && !live_run_ids.contains(r.id.as_str()))
            {
                run.status = BotAutomationRunStatus::Failed;
                run.error = Some(INTERRUPTED_RUN_ERROR.into());
                run.finished_at = Some(now);
                run.duration_ms = now.saturating_sub(run.started_at);
                settled_runs += 1;
                if let Some(iid) = run.item_id.clone().filter(|id| !id.is_empty()) { item_ids.push(iid); }
                auto_ids.push(run.automation_id.clone());
            }
            let mut settled_tasks = 0usize;
            for bot in &mut inner.bots {
                let mut bot_dirty = false;
                for session in &mut bot.sessions {
                    if !session.is_active_task() {
                        continue;
                    }
                    let live_in_orch = session.worker_id.as_deref().is_some_and(|wid| active_worker_ids.contains(wid));
                    if live_in_orch {
                        continue;
                    }
                    session.worker_status = Some("interrupted".to_string());
                    session.updated_at = now;
                    settled_tasks += 1;
                    bot_dirty = true;
                }
                if bot_dirty {
                    bot.updated_at = now;
                }
            }
            if settled_runs == 0 && settled_tasks == 0 { return 0; }
            let mut notified = 0usize;
            if settled_runs > 0 {
                for auto in inner.automations.iter_mut().filter(|a| auto_ids.iter().any(|id| id == &a.id)) {
                    auto.last_run_at = Some(now);
                    auto.last_status = Some(BotAutomationRunStatus::Failed);
                    auto.last_summary = Some(INTERRUPTED_RUN_ERROR.into());
                    auto.updated_at = now;
                }
                for item in inner.items.iter_mut().filter(|i| item_ids.iter().any(|id| id == &i.id)) {
                    item.updates.push(note_update(INTERRUPTED_RUN_NOTE, now));
                    notified += 1;
                }
                if let Err(e) = self.persist_automations_locked(&inner) { log("bots", "failed to persist recovered runs", Some(&e)); }
                if notified > 0 {
                    if let Err(e) = self.persist_items_locked(&inner) { log("bots", "failed to persist item notes after recovery", Some(&e)); }
                }
            }
            if settled_tasks > 0 {
                if let Err(e) = self.persist_registry_locked(&inner) { log("bots", "failed to persist recovered task sessions", Some(&e)); }
            }
            (settled_runs, settled_tasks, notified)
        };
        log("bots", &format!("recovered {settled_runs} interrupted run(s), {settled_tasks} task session(s), {notified_items} item note(s)"), None);
        self.emit_changed("runs_recovered");
        settled_runs + settled_tasks
    }

    pub fn sweep_orphaned_items(&self, now: u64) -> usize {
        self.sweep_orphaned_items_with_query(
            now,
            |svc| svc.query_authoritative_workers(),
            mt_host::host_spi::parent_session_state,
            mt_host::host_spi::send_prompt,
        )
    }

    /// Run an orphan sweep only when `query` yields a confirmed worker snapshot; on
    /// `None` (backend unknown / not ready) skip the entire round and send no wakes.
    pub(crate) fn sweep_orphaned_items_with_query<Q, P, S>(
        &self,
        now: u64,
        query: Q,
        probe_state: P,
        send_fn: S,
    ) -> usize
    where
        Q: Fn(&Self) -> Option<(Vec<HostWorkerRecord>, HostLiveWork)>,
        P: Fn(&str) -> HostSessionState,
        S: Fn(&str, &str, &str) -> Result<(), String>,
    {
        let Some((workers, _)) = query(self) else { return 0 };
        self.sweep_orphaned_items_with_workers(now, &workers, probe_state, send_fn)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn sweep_orphaned_items_with<P, S>(&self, now: u64, probe_state: P, send_fn: S) -> usize
    where P: Fn(&str) -> HostSessionState, S: Fn(&str, &str, &str) -> Result<(), String> {
        let workers = mt_host::host_spi::list_workers(None);
        self.sweep_orphaned_items_with_workers(now, &workers, probe_state, send_fn)
    }

    pub(crate) fn sweep_orphaned_items_with_workers<P, S>(
        &self,
        now: u64,
        workers: &[HostWorkerRecord],
        probe_state: P,
        send_fn: S,
    ) -> usize
    where P: Fn(&str) -> HostSessionState, S: Fn(&str, &str, &str) -> Result<(), String> {
        if !self.is_enabled() { return 0; }
        let candidates: Vec<(BotItem, String, String)> = {
            let inner = self.inner.lock_or_recover();
            let live = LiveWork {
                live_run_item_ids: inner.runs.iter().filter(|r| r.status == BotAutomationRunStatus::Running).filter_map(|r| r.item_id.clone()).collect(),
                live_worker_item_ids: inner.items.iter()
                    .filter(|item| item.status == BotItemStatus::Working && item_has_active_task_worker(item, &inner.bots, workers))
                    .map(|item| item.id.clone())
                    .collect(),
                queued_item_ids: inner.delivery_queue.entries().iter().filter_map(|d| d.item_id.clone()).collect(),
            };
            inner.items.iter().filter_map(|item| {
                let bot = inner.bots.iter().find(|b| b.id == item.bot_id && b.status == BotStatus::Active)?;
                let sid = crate::service::resolve_delivery_session(bot, item.session_id.as_deref().unwrap_or_default());
                (!sid.is_empty() && is_orphaned_working_item(item, &live, false, now)).then(|| (item.clone(), bot.id.clone(), sid))
            }).take(MAX_ORPHAN_WAKES_PER_SWEEP).collect()
        };
        let mut woken = 0usize;
        for (item, bot_id, session_id) in candidates {
            if matches!(probe_state(&session_id), HostSessionState::RpcBusy { .. }) { continue; }
            let claimed = {
                let mut inner = self.inner.lock_or_recover();
                let still_working = inner.items.iter().any(|i| i.id == item.id && i.status == BotItemStatus::Working);
                let queued = inner.delivery_queue.entries().iter().any(|d| d.item_id.as_deref() == Some(item.id.as_str()));
                let has_live_worker = inner.items.iter().find(|i| i.id == item.id).is_some_and(|cur| {
                    item_has_active_task_worker(cur, &inner.bots, workers)
                });
                if still_working && !queued && !has_live_worker {
                    if let Some(cur) = inner.items.iter_mut().find(|i| i.id == item.id) {
                        cur.updates.push(note_update(ORPHAN_NOTE, now));
                        if let Err(e) = self.persist_items_locked(&inner) { log("bots", "failed to persist orphan item note", Some(&e)); }
                        true
                    } else { false }
                } else { false }
            };
            if !claimed { continue; }
            let prompt = orphan_wake_prompt(&item);
            let delivered = self.deliver_or_queue_with_attachments(
                &bot_id, &session_id, BotDeliveryKind::Recovery, Some(item.id.clone()),
                prompt.clone(), Vec::new(), false, &probe_state, &send_fn,
            );
            self.emit_wake(BotWakeEvent { bot_id, session_id: session_id.clone(), item_id: item.id.clone(), prompt, delivered });
            woken += 1;
            log("bots", &format!("orphan item {} re-woken (session {session_id}, delivered={delivered})", item.id), None);
        }
        if woken > 0 { self.emit_changed("orphan_items_recovered"); }
        woken
    }

    pub fn rehome_orphaned_deliveries(&self) -> usize {
        let (mut retire, mut moves) = (Vec::new(), Vec::new());
        {
            let inner = self.inner.lock_or_recover();
            for d in inner.delivery_queue.entries() {
                let Some(bot) = inner.bots.iter().find(|b| b.id == d.bot_id) else { continue };
                if bot.sessions.iter().any(|s| s.id == d.session_id || s.session_id == d.session_id) { continue; }
                let closed = d.item_id.as_deref().is_some_and(|id| {
                    inner.items.iter().any(|i| i.id == id && i.status.is_terminal())
                });
                if closed { retire.push(d.id.clone()); continue; }
                let target = crate::service::resolve_delivery_session(bot, "");
                if !target.is_empty() && target != d.session_id { moves.push((d.id.clone(), target)); }
            }
        }
        if retire.is_empty() && moves.is_empty() { return 0; }
        let mut inner = self.inner.lock_or_recover();
        let retired = retire.into_iter().filter(|id| inner.delivery_queue.remove_entry(id)).count();
        let moved = moves.into_iter().filter(|(id, t)| inner.delivery_queue.reassign(id, t)).count();
        if retired > 0 { log("bots", &format!("retired {retired} queued delivery(ies) for closed items"), None); }
        if retired + moved > 0 {
            if let Err(e) = self.persist_runtime_state_locked(&inner) { log("bots", "failed to persist re-homed deliveries", Some(&e)); }
        }
        drop(inner);
        if retired + moved > 0 { self.emit_changed("deliveries_rehomed"); }
        moved
    }

    pub fn flush_delivery_queue(&self) -> usize {
        self.flush_delivery_queue_with(mt_host::host_spi::parent_session_state, mt_host::host_spi::send_prompt)
    }

    pub(crate) fn flush_delivery_queue_with<P, S>(&self, probe_state: P, send_fn: S) -> usize
    where P: Fn(&str) -> HostSessionState, S: Fn(&str, &str, &str) -> Result<(), String> {
        if !self.is_enabled() { return 0; }
        let sessions: Vec<String> = {
            let inner = self.inner.lock_or_recover();
            let mut seen = HashSet::new();
            inner.delivery_queue.entries().iter()
                .filter(|d| !d.held_by_owner && seen.insert(d.session_id.clone()))
                .map(|d| d.session_id.clone()).collect()
        };
        sessions.into_iter().map(|sid| self.drain_session_queue_with(&sid, &probe_state, &send_fn)).sum()
    }
}
/// One-shot startup recovery used by the scheduler. Returns `true` only when the
/// orchestration backend was confirmed ready and startup recovery actually ran;
/// returns `false` when skipped because backend readiness is still unknown.
pub(crate) fn run_startup_recovery_once(svc: &BotsService, now: u64) -> bool {
    run_startup_recovery_once_with_query(
        svc,
        now,
        |s| s.query_authoritative_workers(),
        mt_host::host_spi::parent_session_state,
        mt_host::host_spi::send_prompt,
    )
}

pub(crate) fn run_startup_recovery_once_with_query<Q, P, S>(
    svc: &BotsService,
    now: u64,
    query: Q,
    probe_state: P,
    send_fn: S,
) -> bool
where
    Q: Fn(&BotsService) -> Option<(Vec<HostWorkerRecord>, HostLiveWork)>,
    P: Fn(&str) -> HostSessionState,
    S: Fn(&str, &str, &str) -> Result<(), String>,
{
    if svc.recover_with_worker_query(now, &query).is_none() {
        log("bots", "startup recovery deferred: worker backend not ready yet", None);
        return false;
    }
    svc.rehome_orphaned_deliveries();
    svc.flush_delivery_queue_with(&probe_state, &send_fn);
    let _ = svc.sweep_orphaned_items_with_query(now, &query, probe_state, send_fn);
    true
}

// ---------------------------------------------------------------------------
// Read-only orchestration backend readiness & worker-list probes
// ---------------------------------------------------------------------------

const AGENT_HOST_PROTOCOL_VERSION: u64 = 2;
const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const MAX_PROBE_REPLY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_HEALTH_BYTES: u64 = 64 * 1024;

/// Query a live agent host over NDJSON for the real orchestration worker list and live
/// work stats. Returns `Ok(None)` when there is no usable discovery file (local mode),
/// and `Err` on connect/handshake/RPC failure (caller must treat `Err` as Unknown, never `[]`).
pub(crate) fn probe_agent_host_registry(data_dir: &Path) -> Result<Option<(Vec<HostWorkerRecord>, HostLiveWork)>, String> {
    let Ok(text) = std::fs::read_to_string(data_dir.join("agent-host.json")) else {
        return Ok(None);
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(None);
    };
    if val.get("protocol").and_then(serde_json::Value::as_u64) != Some(AGENT_HOST_PROTOCOL_VERSION) {
        return Ok(None);
    }
    let addr_raw = val.get("addr").and_then(serde_json::Value::as_str).unwrap_or("").trim();
    let token = val.get("token").and_then(serde_json::Value::as_str).unwrap_or("");
    if addr_raw.is_empty() || token.is_empty() {
        return Ok(None);
    }
    let addr: SocketAddr = addr_raw.parse().map_err(|e| format!("invalid agent host addr '{addr_raw}': {e}"))?;

    let mut stream = TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).map_err(|e| e.to_string())?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_TIMEOUT));
    let read_half = stream.try_clone().map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(read_half);

    write_probe_line(&mut stream, &serde_json::json!({
        "type": "hello",
        "protocol": AGENT_HOST_PROTOCOL_VERSION,
        "token": token,
        "clientId": format!("bots-recovery-{}", std::process::id()),
        "role": "controller",
    }))?;
    let hello = read_probe_line(&mut reader)?;
    if hello.get("type").and_then(serde_json::Value::as_str) != Some("ready")
        || hello.get("protocol").and_then(serde_json::Value::as_u64) != Some(AGENT_HOST_PROTOCOL_VERSION)
    {
        return Err("agent host hello did not return compatible ready response".into());
    }

    write_probe_line(&mut stream, &serde_json::json!({
        "type": "req", "rid": 1, "op": "orch", "orchOp": "list_workers", "payload": {},
    }))?;
    let list_reply = read_probe_reply(&mut reader, 1)?;
    let workers = parse_host_workers(&list_reply)?;

    write_probe_line(&mut stream, &serde_json::json!({
        "type": "req", "rid": 2, "op": "stats",
    }))?;
    let stats_reply = read_probe_reply(&mut reader, 2)?;
    if !stats_reply.is_object() {
        return Err("agent host stats reply is not an object".into());
    }
    let live = HostLiveWork {
        worker_ids: json_string_array(stats_reply.get("liveWorkerIds")),
        automation_run_ids: json_string_array(stats_reply.get("liveAutomationRunIds")),
    };
    Ok(Some((workers, live)))
}

fn write_probe_line(stream: &mut TcpStream, value: &serde_json::Value) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    stream.write_all(&bytes).and_then(|()| stream.flush()).map_err(|e| e.to_string())
}

fn read_probe_line<R: BufRead>(reader: &mut R) -> Result<serde_json::Value, String> {
    let mut limited = reader.take(MAX_PROBE_REPLY_BYTES);
    let mut line = String::new();
    let n = limited.read_line(&mut line).map_err(|e| e.to_string())?;
    if n == 0 || !line.ends_with('\n') {
        return Err("agent host closed connection or truncated reply line".into());
    }
    serde_json::from_str(line.trim_end()).map_err(|e| format!("invalid agent host json reply: {e}"))
}

fn read_probe_reply<R: BufRead>(reader: &mut R, expected_rid: u64) -> Result<serde_json::Value, String> {
    let reply = read_probe_line(reader)?;
    if reply.get("type").and_then(serde_json::Value::as_str) != Some("reply")
        || reply.get("rid").and_then(serde_json::Value::as_u64) != Some(expected_rid)
    {
        return Err("unexpected agent host reply frame".into());
    }
    if reply.get("ok").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err("agent host reply reported ok=false".into());
    }
    Ok(reply.get("result").cloned().unwrap_or(serde_json::Value::Null))
}

fn json_string_array(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).map(ToOwned::to_owned).collect())
        .unwrap_or_default()
}

pub(crate) fn parse_host_workers(result: &serde_json::Value) -> Result<Vec<HostWorkerRecord>, String> {
    let arr = result.as_array().ok_or_else(|| "list_workers result is not an array".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(id) = item.get("id").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            return Err("worker entry in list_workers reply is missing id".into());
        };
        let status = match item.get("status").and_then(serde_json::Value::as_str).unwrap_or("") {
            "running" => HostWorkerStatus::Running,
            "waiting_answer" => HostWorkerStatus::WaitingAnswer,
            "completed" => HostWorkerStatus::Completed,
            "failed" => HostWorkerStatus::Failed,
            "cancelled" => HostWorkerStatus::Cancelled,
            _ => HostWorkerStatus::Interrupted,
        };
        out.push(HostWorkerRecord {
            id: id.to_string(),
            title: item.get("title").and_then(serde_json::Value::as_str).unwrap_or("").to_string(),
            status,
            parent_session_id: item.get("parentSessionId").and_then(serde_json::Value::as_str).unwrap_or("").to_string(),
            bot_item_id: item
                .get("botItemId")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
        });
    }
    Ok(out)
}

fn http_health_ok(base_url: &str, token: &str) -> bool {
    if token.trim().is_empty() || token.contains(['\r', '\n']) {
        return false;
    }
    let Some(rest) = base_url.trim().strip_prefix("http://") else { return false };
    let host_port = rest.split('/').next().unwrap_or("");
    if host_port.is_empty() || host_port.contains(['\r', '\n']) {
        return false;
    }
    let Ok(mut addrs) = host_port.to_socket_addrs() else { return false };
    let Some(addr) = addrs.next() else { return false };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(800)) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1200)));
    let req = format!(
        "GET /v1/health HTTP/1.1\r\nHost: {host_port}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    if (&mut stream).take(MAX_HEALTH_BYTES).read_to_end(&mut buf).is_err() {
        return false;
    }
    let Ok(text) = std::str::from_utf8(&buf) else { return false };
    let Some(first_line) = text.lines().next() else { return false };
    first_line.starts_with("HTTP/1.1 200") || first_line.starts_with("HTTP/1.0 200")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery_queue::BotQueuedDelivery;
    use crate::now_ms;
    use crate::scheduler::{AutomationExecRequest, AutomationExecResult, AutomationRunner};
    use crate::types::{
        BotAutomationRun, BotAutomationTrigger, BotCreateInput, BotItemCreateInput,
        BotItemUpdateInput,
    };
    use crate::BotsService;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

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

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-recovery-{label}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn idle(_session: &str) -> HostSessionState {
        HostSessionState::RpcIdle {
            tab_id: "tab-1".to_string(),
            agent: "claude".to_string(),
        }
    }

    fn offline(_session: &str) -> HostSessionState {
        HostSessionState::TerminalOrOffline
    }

    fn bot_with_item(svc: &BotsService, status: BotItemStatus, updated_at: u64) -> String {
        let bot = svc
            .create_bot(BotCreateInput {
                name: "Recovery Bot".to_string(),
                ..Default::default()
            })
            .unwrap();
        let item = svc
            .create_item(BotItemCreateInput {
                bot_id: bot.id.clone(),
                session_id: Some(bot.sessions[0].session_id.clone()),
                title: "Review the sweep".to_string(),
                description: None,
                status: Some(status),
                priority: None,
                question: None,
                artifacts: None,
                kind: None,
                attachments: None,
            })
            .unwrap();
        // Backdate so the grace window has elapsed.
        {
            let mut inner = svc.inner.lock_or_recover();
            let stored = inner.items.iter_mut().find(|i| i.id == item.id).unwrap();
            stored.updated_at = updated_at;
        }
        item.id
    }

    #[test]
    fn settles_runs_left_running_and_notes_their_item() {
        let dir = temp_dir("settle");
        let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
        let item_id = bot_with_item(&svc, BotItemStatus::Working, now_ms() - 60_000);

        let started_at = now_ms() - 120_000;
        {
            let mut inner = svc.inner.lock_or_recover();
            let bot_id = inner.bots[0].id.clone();
            inner.runs.push(BotAutomationRun {
                id: "run_orphan".to_string(),
                automation_id: "auto_1".to_string(),
                bot_id,
                trigger: BotAutomationTrigger::Schedule,
                status: BotAutomationRunStatus::Running,
                started_at,
                finished_at: None,
                duration_ms: 0,
                summary: None,
                error: None,
                session_id: None,
                item_id: Some(item_id.clone()),
                attempts: 1,
                retried_reason: None,
                activity: Vec::new(),
                has_transcript: false,
                kind: None,
                extra: serde_json::Map::new(),
            });
        }

        let now = now_ms();
        assert_eq!(svc.recover_after_restart_with_workers(now, &[]), 1);

        let snap = svc.snapshot();
        let run = snap.runs.iter().find(|r| r.id == "run_orphan").unwrap();
        assert_eq!(run.status, BotAutomationRunStatus::Failed);
        assert_eq!(run.error.as_deref(), Some(INTERRUPTED_RUN_ERROR));
        assert_eq!(run.finished_at, Some(now));
        assert_eq!(run.duration_ms, now - started_at);

        let item = snap.items.iter().find(|i| i.id == item_id).unwrap();
        assert!(item.updates.iter().any(|u| u.text == INTERRUPTED_RUN_NOTE));
        assert_eq!(item.status, BotItemStatus::Working);

        // Settled runs survive a reload, so the record is not re-litigated on boot.
        let reloaded = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let run = reloaded
            .snapshot()
            .runs
            .into_iter()
            .find(|r| r.id == "run_orphan")
            .unwrap();
        assert_eq!(run.status, BotAutomationRunStatus::Failed);
    }

    #[test]
    fn live_host_runs_and_workers_survive_restart_while_missing_ones_settle() {
        let dir = temp_dir("live-host");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let now = now_ms();
        let item_live = bot_with_item(&svc, BotItemStatus::Working, now - 60_000);
        let item_dead = bot_with_item(&svc, BotItemStatus::Working, now - 60_000);
        {
            let mut inner = svc.inner.lock_or_recover();
            let bot_id = inner.bots[0].id.clone();
            let base = inner.bots[0].sessions[0].clone();
            for (tab_id, worker_id) in [("tab-live", "wrk_live"), ("tab-dead", "wrk_dead")] {
                let mut session = base.clone();
                session.id = tab_id.to_string();
                session.title = tab_id.to_string();
                session.session_id = format!("session-{tab_id}");
                session.source = crate::types::BotSessionSource::Task;
                session.worker_id = Some(worker_id.to_string());
                session.worker_status = Some("running".to_string());
                inner.bots[0].sessions.push(session);
            }
            for (run_id, automation_id, item_id) in [
                ("run_live", "auto_live", Some(item_live.clone())),
                ("run_dead", "auto_dead", Some(item_dead.clone())),
            ] {
                inner.runs.push(BotAutomationRun {
                    id: run_id.to_string(),
                    automation_id: automation_id.to_string(),
                    bot_id: bot_id.clone(),
                    trigger: BotAutomationTrigger::Schedule,
                    status: BotAutomationRunStatus::Running,
                    started_at: now - 60_000,
                    finished_at: None,
                    duration_ms: 0,
                    summary: None,
                    error: None,
                    session_id: None,
                    item_id,
                    attempts: 1,
                    retried_reason: None,
                    activity: Vec::new(),
                    has_transcript: false,
                    kind: None,
                    extra: serde_json::Map::new(),
                });
            }
        }
        let live = mt_host::host_spi::HostLiveWork {
            worker_ids: vec!["wrk_live".to_string()],
            automation_run_ids: vec!["run_live".to_string()],
        };
        assert_eq!(svc.recover_after_restart_with_live_work(now, &[], &live), 2);

        let snap = svc.snapshot();
        let run_live = snap.runs.iter().find(|r| r.id == "run_live").unwrap();
        assert_eq!(run_live.status, BotAutomationRunStatus::Running);
        let run_dead = snap.runs.iter().find(|r| r.id == "run_dead").unwrap();
        assert_eq!(run_dead.status, BotAutomationRunStatus::Failed);
        assert_eq!(run_dead.error.as_deref(), Some(INTERRUPTED_RUN_ERROR));
        let item_live = snap.items.iter().find(|i| i.id == item_live).unwrap();
        assert!(!item_live.updates.iter().any(|u| u.text == INTERRUPTED_RUN_NOTE));
        let item_dead = snap.items.iter().find(|i| i.id == item_dead).unwrap();
        assert!(item_dead.updates.iter().any(|u| u.text == INTERRUPTED_RUN_NOTE));
        let bot = snap.bots.iter().find(|b| b.id == snap.bots[0].id).unwrap();
        let live_session = bot.sessions.iter().find(|s| s.id == "tab-live").unwrap();
        assert_eq!(live_session.worker_status.as_deref(), Some("running"));
        let dead_session = bot.sessions.iter().find(|s| s.id == "tab-dead").unwrap();
        assert_eq!(dead_session.worker_status.as_deref(), Some("interrupted"));
    }

    #[test]
    fn orphan_predicate_requires_no_live_work() {
        let dir = temp_dir("predicate");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let now = now_ms();
        let item_id = bot_with_item(&svc, BotItemStatus::Working, now - ORPHAN_GRACE_MS - 1);
        let item = svc
            .snapshot()
            .items
            .into_iter()
            .find(|i| i.id == item_id)
            .unwrap();
        let empty = LiveWork::default();

        assert!(is_orphaned_working_item(&item, &empty, false, now));
        // A busy session is live work even with nothing queued.
        assert!(!is_orphaned_working_item(&item, &empty, true, now));

        let mut live = LiveWork::default();
        live.queued_item_ids.insert(item.id.clone());
        assert!(!is_orphaned_working_item(&item, &live, false, now));
        let mut live = LiveWork::default();
        live.live_run_item_ids.insert(item.id.clone());
        assert!(!is_orphaned_working_item(&item, &live, false, now));
        let mut live = LiveWork::default();
        live.live_worker_item_ids.insert(item.id.clone());
        assert!(!is_orphaned_working_item(&item, &live, false, now));

        // Fresh activity inside the grace window never trips.
        assert!(!is_orphaned_working_item(
            &item,
            &empty,
            false,
            now - ORPHAN_GRACE_MS + 1
        ));

        // Planned items are not claims of work in flight.
        let mut planned = item.clone();
        planned.status = BotItemStatus::Planned;
        assert!(!is_orphaned_working_item(&planned, &empty, false, now));

        // The note latches for the retry window, then the item is nudged again.
        let mut noted = item.clone();
        noted.updates.push(BotItemUpdate {
            id: "upd_note".to_string(),
            author: BotItemAuthor::System,
            text: ORPHAN_NOTE.to_string(),
            status: None,
            created_at: now - 1_000,
            attachments: Vec::new(),
        });
        assert!(!is_orphaned_working_item(&noted, &empty, false, now));
        let mut stale_note = noted.clone();
        stale_note.updates[0].created_at = now - ORPHAN_RETRY_MS - 1;
        assert!(is_orphaned_working_item(&stale_note, &empty, false, now));
    }

    #[test]
    fn sweep_wakes_orphan_once_and_skips_queued_or_busy() {
        let dir = temp_dir("sweep");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let now = now_ms();
        let item_id = bot_with_item(&svc, BotItemStatus::Working, now - ORPHAN_GRACE_MS - 1);

        let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_ref = Arc::clone(&sent);
        let send = move |_tab: &str, _agent: &str, prompt: &str| -> Result<(), String> {
            sent_ref.lock().unwrap().push(prompt.to_string());
            Ok(())
        };

        assert_eq!(svc.sweep_orphaned_items_with(now, idle, send), 1);
        {
            let prompts = sent.lock().unwrap();
            assert_eq!(prompts.len(), 1);
            assert!(prompts[0].contains(&item_id));
        }
        let item = svc
            .snapshot()
            .items
            .into_iter()
            .find(|i| i.id == item_id)
            .unwrap();
        assert!(item.updates.iter().any(|u| u.text == ORPHAN_NOTE));
        // `updated_at` stays where the bot left it: the item is still stale.
        assert_eq!(item.updated_at, now - ORPHAN_GRACE_MS - 1);

        // The note latches: a second tick inside the retry window sends nothing.
        assert_eq!(
            svc.sweep_orphaned_items_with(now + 1_000, idle, idle_send),
            0
        );
    }

    fn idle_send(_tab: &str, _agent: &str, _prompt: &str) -> Result<(), String> {
        Ok(())
    }

    #[test]
    fn busy_session_is_left_alone() {
        let dir = temp_dir("busy");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let now = now_ms();
        bot_with_item(&svc, BotItemStatus::Working, now - ORPHAN_GRACE_MS - 1);

        let busy = |_s: &str| HostSessionState::RpcBusy {
            tab_id: "tab-1".to_string(),
            agent: "claude".to_string(),
        };
        assert_eq!(svc.sweep_orphaned_items_with(now, busy, idle_send), 0);
    }

    #[test]
    fn flush_delivers_queued_answer_once_session_is_idle() {
        let dir = temp_dir("flush");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let bot = svc
            .create_bot(BotCreateInput {
                name: "Queue Bot".to_string(),
                ..Default::default()
            })
            .unwrap();
        let session_id = bot.sessions[0].session_id.clone();

        // Enqueue while the tab is offline: the boot-time state this test models.
        svc.deliver_or_queue_with(
            &bot.id,
            &session_id,
            BotDeliveryKind::ItemAnswer,
            None,
            "answer the owner gave before the restart".to_string(),
            false,
            offline,
            |_t: &str, _a: &str, _p: &str| Err("offline".to_string()),
        );
        assert_eq!(svc.snapshot().queued_deliveries.len(), 1);

        let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_ref = Arc::clone(&sent);
        let send = move |_tab: &str, _agent: &str, prompt: &str| -> Result<(), String> {
            sent_ref.lock().unwrap().push(prompt.to_string());
            Ok(())
        };

        assert_eq!(svc.flush_delivery_queue_with(idle, send), 1);
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(svc.snapshot().queued_deliveries.is_empty());

        // Nothing left to flush.
        assert_eq!(svc.flush_delivery_queue_with(idle, idle_send), 0);
    }

    #[test]
    fn deleting_a_thread_rehomes_its_queued_answer() {
        let dir = temp_dir("rehome");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let bot = svc
            .create_bot(BotCreateInput {
                name: "Thread Bot".to_string(),
                ..Default::default()
            })
            .unwrap();
        let first = bot.sessions[0].clone();
        let second = svc.session_create(&bot.id, Some("Doomed".to_string()), None).unwrap();

        // The owner answers while the thread's tab is closed: the wake queues.
        svc.deliver_or_queue_with(
            &bot.id,
            &second.session_id,
            BotDeliveryKind::ItemAnswer,
            None,
            "answer given before the thread was deleted".to_string(),
            false,
            offline,
            |_t: &str, _a: &str, _p: &str| Err("offline".to_string()),
        );
        assert_eq!(svc.snapshot().queued_deliveries.len(), 1);

        svc.session_delete(&bot.id, &second.id).unwrap();
        // Deleting the thread no longer discards the queued answer.
        let queued = svc.snapshot().queued_deliveries;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].session_id, second.session_id);

        // The next sweep re-homes it onto the surviving thread and delivers it.
        assert_eq!(svc.rehome_orphaned_deliveries(), 1);
        let queued = svc.snapshot().queued_deliveries;
        assert_eq!(queued.len(), 1);
        assert_ne!(queued[0].session_id, second.session_id);
        assert!(queued[0].session_id == first.id || queued[0].session_id == first.session_id);

        let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_ref = Arc::clone(&sent);
        let send = move |_tab: &str, _agent: &str, prompt: &str| -> Result<(), String> {
            sent_ref.lock().unwrap().push(prompt.to_string());
            Ok(())
        };
        assert_eq!(svc.flush_delivery_queue_with(idle, send), 1);
        assert!(sent.lock().unwrap()[0].contains("thread was deleted"));
    }

    #[test]
    fn rehome_leaves_live_thread_deliveries_alone() {
        let dir = temp_dir("rehome-live");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let bot = svc
            .create_bot(BotCreateInput {
                name: "Live Bot".to_string(),
                ..Default::default()
            })
            .unwrap();
        svc.deliver_or_queue_with(
            &bot.id,
            &bot.sessions[0].session_id,
            BotDeliveryKind::ItemAnswer,
            None,
            "still addressed to a live thread".to_string(),
            false,
            offline,
            |_t: &str, _a: &str, _p: &str| Err("offline".to_string()),
        );
        assert_eq!(svc.rehome_orphaned_deliveries(), 0);
        assert_eq!(
            svc.snapshot().queued_deliveries[0].session_id,
            bot.sessions[0].session_id
        );
    }

    #[test]
    fn rehome_moves_synthetic_run_session_ids() {
        let dir = temp_dir("rehome-synthetic");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let bot = svc
            .create_bot(BotCreateInput {
                name: "Synthetic Bot".to_string(),
                ..Default::default()
            })
            .unwrap();
        {
            let mut inner = svc.inner.lock_or_recover();
            inner.delivery_queue.enqueue(BotQueuedDelivery {
                id: "d_run".to_string(),
                bot_id: bot.id.clone(),
                session_id: "botrun_run_123".to_string(),
                kind: BotDeliveryKind::ItemAnswer,
                item_id: None,
                request_id: None,
                prompt: "wake raised by a scheduled run".to_string(),
                attachments: Vec::new(),
                held_by_owner: false,
                created_at: now_ms(),
            });
        }
        assert_eq!(svc.rehome_orphaned_deliveries(), 1);
        let queued = svc.snapshot().queued_deliveries;
        assert_eq!(queued.len(), 1);
        assert!(queued[0].session_id == bot.sessions[0].id
            || queued[0].session_id == bot.sessions[0].session_id);
    }

    #[test]
    fn rehome_retires_orphans_for_closed_items() {
        let dir = temp_dir("rehome-closed");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let bot = svc
            .create_bot(BotCreateInput {
                name: "Closed Item Bot".to_string(),
                ..Default::default()
            })
            .unwrap();
        let item = svc
            .create_item(BotItemCreateInput {
                bot_id: bot.id.clone(),
                session_id: Some(bot.sessions[0].session_id.clone()),
                title: "Already settled".to_string(),
                description: None,
                status: Some(BotItemStatus::Done),
                priority: None,
                question: None,
                artifacts: None,
                kind: None,
                attachments: None,
            })
            .unwrap();
        {
            let mut inner = svc.inner.lock_or_recover();
            inner.delivery_queue.enqueue(BotQueuedDelivery {
                id: "d_closed".to_string(),
                bot_id: bot.id.clone(),
                session_id: "botrun_run_closed".to_string(),
                kind: BotDeliveryKind::ItemAnswer,
                item_id: Some(item.id.clone()),
                request_id: None,
                prompt: "answer for work the owner already closed".to_string(),
                attachments: Vec::new(),
                held_by_owner: false,
                created_at: now_ms(),
            });
        }
        // Retired instead of re-homed: waking the bot would re-run settled work.
        assert_eq!(svc.rehome_orphaned_deliveries(), 0);
        assert!(svc.snapshot().queued_deliveries.is_empty());
    }

    #[test]
    fn closing_an_item_retires_its_queued_delivery() {
        let dir = temp_dir("close-retires");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let bot = svc
            .create_bot(BotCreateInput {
                name: "Closing Bot".to_string(),
                ..Default::default()
            })
            .unwrap();
        let item = svc
            .create_item(BotItemCreateInput {
                bot_id: bot.id.clone(),
                session_id: Some(bot.sessions[0].session_id.clone()),
                title: "Finish the sweep".to_string(),
                description: None,
                status: Some(BotItemStatus::Working),
                priority: None,
                question: None,
                artifacts: None,
                kind: None,
                attachments: None,
            })
            .unwrap();
        {
            let mut inner = svc.inner.lock_or_recover();
            inner.delivery_queue.enqueue(BotQueuedDelivery {
                id: "d_open".to_string(),
                bot_id: bot.id.clone(),
                session_id: bot.sessions[0].session_id.clone(),
                kind: BotDeliveryKind::Recovery,
                item_id: Some(item.id.clone()),
                request_id: None,
                prompt: "wake that was still queued".to_string(),
                attachments: Vec::new(),
                held_by_owner: false,
                created_at: now_ms(),
            });
        }
        svc.update_item(BotItemUpdateInput {
            id: item.id.clone(),
            status: Some(BotItemStatus::Done),
            ..Default::default()
        })
        .unwrap();
        // The wake would land after the owner settled the item, re-opening it.
        assert!(svc.snapshot().queued_deliveries.is_empty());
    }

    #[test]
    fn flush_keeps_held_deliveries_in_the_queue() {
        let dir = temp_dir("flush-held");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let bot = svc
            .create_bot(BotCreateInput {
                name: "Held Bot".to_string(),
                ..Default::default()
            })
            .unwrap();
        let session_id = bot.sessions[0].session_id.clone();
        svc.deliver_or_queue_with(
            &bot.id,
            &session_id,
            BotDeliveryKind::ItemAnswer,
            None,
            "held for the batch".to_string(),
            true,
            offline,
            |_t: &str, _a: &str, _p: &str| Err("offline".to_string()),
        );
        assert_eq!(svc.flush_delivery_queue_with(idle, idle_send), 0);
        assert_eq!(svc.snapshot().queued_deliveries.len(), 1);
    }

    #[test]
    fn queued_item_delivery_is_not_an_orphan() {
        let dir = temp_dir("queued");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let now = now_ms();
        let item_id = bot_with_item(&svc, BotItemStatus::Working, now - ORPHAN_GRACE_MS - 1);
        let bot_id = svc.snapshot().items[0].bot_id.clone();
        {
            let mut inner = svc.inner.lock_or_recover();
            let session_id = inner.bots[0].sessions[0].session_id.clone();
            inner.delivery_queue.enqueue(BotQueuedDelivery {
                id: "d_1".to_string(),
                bot_id,
                session_id,
                kind: BotDeliveryKind::ItemAnswer,
                item_id: Some(item_id),
                request_id: None,
                prompt: "still queued".to_string(),
                attachments: Vec::new(),
                held_by_owner: false,
                created_at: now - 1_000,
            });
        }
        assert_eq!(svc.sweep_orphaned_items_with(now, idle, idle_send), 0);
    }

    fn sync_task_worker(
        svc: &BotsService,
        bot_id: &str,
        parent_session_id: &str,
        worker_id: &str,
        status: &str,
    ) {
        svc.sync_worker_session(
            bot_id,
            &mt_host::host_spi::BotWorkerSessionSync {
                worker_id: worker_id.to_string(),
                parent_session_id: parent_session_id.to_string(),
                tab_id: format!("orch-{worker_id}"),
                session_id: format!("conv-{worker_id}"),
                title: format!("Task {worker_id}"),
                agent: "pi".to_string(),
                cwd: "C:/work".to_string(),
                status: status.to_string(),
                worktree_path: None,
            },
        );
    }

    fn backdate_item(svc: &BotsService, item_id: &str, updated_at: u64) {
        let mut inner = svc.inner.lock_or_recover();
        let stored = inner.items.iter_mut().find(|i| i.id == item_id).unwrap();
        stored.updated_at = updated_at;
    }

    #[test]
    fn active_task_worker_sessions_are_not_orphans() {
        let dir = temp_dir("active-task-workers");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let now = now_ms();
        let stale_ts = now - ORPHAN_GRACE_MS - 1;

        let item_running = bot_with_item(&svc, BotItemStatus::Working, stale_ts);
        let snap = svc.snapshot();
        let bot_id = snap.bots[0].id.clone();
        let main_sid = snap.bots[0].sessions[0].session_id.clone();

        // Active running worker linked to item_running.
        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-run", "running");
        svc.link_worker_to_item(&bot_id, &item_running, "wrk-run", Some("Run worker"))
            .unwrap();
        backdate_item(&svc, &item_running, stale_ts);

        // Active waiting_answer worker linked to a second item on the same bot.
        let item_waiting = svc
            .create_item(BotItemCreateInput {
                bot_id: bot_id.clone(),
                session_id: Some(main_sid.clone()),
                title: "Waiting on owner".to_string(),
                description: None,
                status: Some(BotItemStatus::Working),
                priority: None,
                question: None,
                artifacts: None,
                kind: None,
                attachments: None,
            })
            .unwrap()
            .id;
        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-wait", "waiting_answer");
        svc.link_worker_to_item(&bot_id, &item_waiting, "wrk-wait", Some("Wait worker"))
            .unwrap();
        backdate_item(&svc, &item_waiting, stale_ts);

        // Item directly owned by an active Task session (`item.session_id == task.id`).
        let item_task_session = svc
            .create_item(BotItemCreateInput {
                bot_id: bot_id.clone(),
                session_id: Some("orch-wrk-direct".to_string()),
                title: "Direct task session item".to_string(),
                description: None,
                status: Some(BotItemStatus::Working),
                priority: None,
                question: None,
                artifacts: None,
                kind: None,
                attachments: None,
            })
            .unwrap()
            .id;
        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-direct", "waiting");
        backdate_item(&svc, &item_task_session, stale_ts);

        let orch_workers: Vec<mt_host::host_spi::HostWorkerRecord> = [
            ("wrk-run", mt_host::host_spi::HostWorkerStatus::Running),
            ("wrk-wait", mt_host::host_spi::HostWorkerStatus::WaitingAnswer),
            ("wrk-direct", mt_host::host_spi::HostWorkerStatus::WaitingAnswer),
        ]
        .into_iter()
        .map(|(id, status)| mt_host::host_spi::HostWorkerRecord {
            id: id.to_string(),
            title: id.to_string(),
            status,
            parent_session_id: main_sid.clone(),
            bot_item_id: None,
        })
        .collect();

        // None of the three items with active task workers should trigger orphan recovery.
        assert_eq!(svc.sweep_orphaned_items_with_workers(now, &orch_workers, idle, idle_send), 0);
        for id in [&item_running, &item_waiting, &item_task_session] {
            let item = svc.get_item(id).unwrap();
            assert!(!item.updates.iter().any(|u| u.text == ORPHAN_NOTE));
        }

        // An unrelated Working item on the same bot without an active worker STILL wakes.
        let unrelated_id = svc
            .create_item(BotItemCreateInput {
                bot_id: bot_id.clone(),
                session_id: Some(main_sid),
                title: "Truly orphaned item".to_string(),
                description: None,
                status: Some(BotItemStatus::Working),
                priority: None,
                question: None,
                artifacts: None,
                kind: None,
                attachments: None,
            })
            .unwrap()
            .id;
        backdate_item(&svc, &unrelated_id, stale_ts);

        let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_ref = Arc::clone(&sent);
        let send = move |_tab: &str, _agent: &str, prompt: &str| -> Result<(), String> {
            sent_ref.lock().unwrap().push(prompt.to_string());
            Ok(())
        };
        assert_eq!(svc.sweep_orphaned_items_with_workers(now, &orch_workers, idle, send), 1);
        let prompts = sent.lock().unwrap();
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].contains(&unrelated_id));
    }

    #[test]
    fn finished_stopped_or_archived_task_worker_triggers_orphan_recovery() {
        use mt_host::host_spi::{HostWorkerRecord, HostWorkerStatus};
        let orch_worker = |id: &str, status: HostWorkerStatus, parent: &str| HostWorkerRecord {
            id: id.to_string(),
            title: id.to_string(),
            status,
            parent_session_id: parent.to_string(),
            bot_item_id: None,
        };
        for (status, orch_status) in [
            ("completed", HostWorkerStatus::Completed),
            ("failed", HostWorkerStatus::Failed),
            ("cancelled", HostWorkerStatus::Cancelled),
            ("stopped", HostWorkerStatus::Cancelled),
            ("interrupted", HostWorkerStatus::Interrupted),
        ] {
            let dir = temp_dir(&format!("terminal-worker-{status}"));
            let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
            let now = now_ms();
            let stale_ts = now - ORPHAN_GRACE_MS - 1;
            let item_id = bot_with_item(&svc, BotItemStatus::Working, stale_ts);
            let snap = svc.snapshot();
            let bot_id = snap.bots[0].id.clone();
            let main_sid = snap.bots[0].sessions[0].session_id.clone();
            let wid = format!("wrk-{status}");

            sync_task_worker(&svc, &bot_id, &main_sid, &wid, "running");
            svc.link_worker_to_item(&bot_id, &item_id, &wid, None).unwrap();
            backdate_item(&svc, &item_id, stale_ts);
            assert_eq!(
                svc.sweep_orphaned_items_with_workers(
                    now,
                    &[orch_worker(&wid, HostWorkerStatus::Running, &main_sid)],
                    idle,
                    idle_send,
                ),
                0
            );

            sync_task_worker(&svc, &bot_id, &main_sid, &wid, status);
            assert_eq!(
                svc.sweep_orphaned_items_with_workers(
                    now,
                    &[orch_worker(&wid, orch_status, &main_sid)],
                    idle,
                    idle_send,
                ),
                1,
                "status={status} should allow orphan recovery"
            );
        }

        // Archived task session (without a live orchestration worker) must also allow recovery.
        let dir = temp_dir("archived-task-worker");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let now = now_ms();
        let stale_ts = now - ORPHAN_GRACE_MS - 1;
        let item_id = bot_with_item(&svc, BotItemStatus::Working, stale_ts);
        let snap = svc.snapshot();
        let bot_id = snap.bots[0].id.clone();
        let main_sid = snap.bots[0].sessions[0].session_id.clone();

        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-arch", "running");
        svc.link_worker_to_item(&bot_id, &item_id, "wrk-arch", None).unwrap();
        backdate_item(&svc, &item_id, stale_ts);
        assert_eq!(
            svc.sweep_orphaned_items_with_workers(
                now,
                &[orch_worker("wrk-arch", HostWorkerStatus::Running, &main_sid)],
                idle,
                idle_send,
            ),
            0
        );

        {
            let mut inner = svc.inner.lock_or_recover();
            let sess = inner.bots[0]
                .sessions
                .iter_mut()
                .find(|s| s.worker_id.as_deref() == Some("wrk-arch"))
                .unwrap();
            sess.archived = true;
        }
        assert_eq!(svc.sweep_orphaned_items_with_workers(now, &[], idle, idle_send), 1);
    }

    #[test]
    fn live_orchestration_worker_status_controls_orphan_detection() {
        let dir = temp_dir("live-orch-workers");
        let svc = BotsService::new_for_test(dir, Arc::new(NoopRunner));
        let now = now_ms();
        let stale_ts = now - ORPHAN_GRACE_MS - 1;
        let item_id = bot_with_item(&svc, BotItemStatus::Working, stale_ts);
        let snap = svc.snapshot();
        let bot_id = snap.bots[0].id.clone();
        let main_sid = snap.bots[0].sessions[0].session_id.clone();

        // Live orchestration worker bound via `bot_item_id` suppresses orphan wake even without a synced session.
        let running_worker = mt_host::host_spi::HostWorkerRecord {
            id: "wrk-live".to_string(),
            title: "Live worker".to_string(),
            status: mt_host::host_spi::HostWorkerStatus::Running,
            parent_session_id: main_sid.clone(),
            bot_item_id: Some(item_id.clone()),
        };
        assert_eq!(
            svc.sweep_orphaned_items_with_workers(now, &[running_worker], idle, idle_send),
            0
        );

        // WaitingAnswer in orchestration also counts as live work.
        let waiting_worker = mt_host::host_spi::HostWorkerRecord {
            id: "wrk-live".to_string(),
            title: "Live worker".to_string(),
            status: mt_host::host_spi::HostWorkerStatus::WaitingAnswer,
            parent_session_id: main_sid.clone(),
            bot_item_id: Some(item_id.clone()),
        };
        assert_eq!(
            svc.sweep_orphaned_items_with_workers(now, &[waiting_worker], idle, idle_send),
            0
        );

        // Real-time terminal status in orchestration overrides a stale "running" BotSessionRecord.
        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-live", "running");
        svc.link_worker_to_item(&bot_id, &item_id, "wrk-live", None).unwrap();
        backdate_item(&svc, &item_id, stale_ts);
        let failed_worker = mt_host::host_spi::HostWorkerRecord {
            id: "wrk-live".to_string(),
            title: "Live worker".to_string(),
            status: mt_host::host_spi::HostWorkerStatus::Failed,
            parent_session_id: main_sid,
            bot_item_id: Some(item_id),
        };
        assert_eq!(
            svc.sweep_orphaned_items_with_workers(now, &[failed_worker], idle, idle_send),
            1
        );
    }

    #[test]
    fn recover_after_restart_interrupts_stale_task_sessions_and_unblocks_orphan_recovery() {
        let dir = temp_dir("restart-task-sessions");
        let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
        let now = now_ms();
        let stale_ts = now - ORPHAN_GRACE_MS - 1;
        let item_id = bot_with_item(&svc, BotItemStatus::Working, stale_ts);
        let snap = svc.snapshot();
        let bot_id = snap.bots[0].id.clone();
        let main_sid = snap.bots[0].sessions[0].session_id.clone();

        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-stale-run", "running");
        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-stale-wait", "waiting_answer");
        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-stale-arch", "running");
        sync_task_worker(&svc, &bot_id, &main_sid, "wrk-already-done", "completed");
        svc.link_worker_to_item(&bot_id, &item_id, "wrk-stale-run", None).unwrap();
        {
            let mut inner = svc.inner.lock_or_recover();
            let arch = inner.bots[0]
                .sessions
                .iter_mut()
                .find(|s| s.worker_id.as_deref() == Some("wrk-stale-arch"))
                .unwrap();
            arch.archived = true;
            inner.items.iter_mut().find(|i| i.id == item_id).unwrap().updated_at = stale_ts;
            svc.persist_registry_locked(&inner).unwrap();
            svc.persist_items_locked(&inner).unwrap();
        }
        drop(svc);

        // Simulate app restart by reloading from disk. Worker list known and empty (`&[]`).
        let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
        assert_eq!(reloaded.recover_after_restart_with_workers(now, &[]), 3);

        let bot = reloaded.get_bot(&bot_id).unwrap();
        for wid in ["wrk-stale-run", "wrk-stale-wait", "wrk-stale-arch"] {
            let sess = bot
                .sessions
                .iter()
                .find(|s| s.worker_id.as_deref() == Some(wid))
                .unwrap();
            assert_eq!(
                sess.worker_status.as_deref(),
                Some("interrupted"),
                "{wid} must be marked interrupted on restart"
            );
        }
        let done = bot
            .sessions
            .iter()
            .find(|s| s.worker_id.as_deref() == Some("wrk-already-done"))
            .unwrap();
        assert_eq!(done.worker_status.as_deref(), Some("completed"));

        // Orphan sweep now wakes the Working item whose pre-restart worker died.
        assert_eq!(reloaded.sweep_orphaned_items_with(now, idle, idle_send), 1);

        // Interrupted status survives another reload and is not re-recovered.
        drop(reloaded);
        let reloaded_again = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
        assert_eq!(reloaded_again.recover_after_restart_with_workers(now + 1_000, &[]), 0);
        let bot_again = reloaded_again.get_bot(&bot_id).unwrap();
        assert_eq!(
            bot_again
                .sessions
                .iter()
                .find(|s| s.worker_id.as_deref() == Some("wrk-stale-run"))
                .unwrap()
                .worker_status
                .as_deref(),
            Some("interrupted")
        );

        // A worker that is genuinely live in orchestration is never clobbered by restart recovery.
        sync_task_worker(&reloaded_again, &bot_id, &main_sid, "wrk-fresh", "running");
        let fresh_worker = mt_host::host_spi::HostWorkerRecord {
            id: "wrk-fresh".to_string(),
            title: "Fresh worker".to_string(),
            status: mt_host::host_spi::HostWorkerStatus::Running,
            parent_session_id: main_sid,
            bot_item_id: None,
        };
        assert_eq!(
            reloaded_again.recover_after_restart_with_workers(now + 2_000, &[fresh_worker]),
            0
        );
        assert_eq!(
            reloaded_again
                .get_bot(&bot_id)
                .unwrap()
                .sessions
                .iter()
                .find(|s| s.worker_id.as_deref() == Some("wrk-fresh"))
                .unwrap()
                .worker_status
                .as_deref(),
            Some("running")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
