//! Restart recovery: interrupted runs, orphaned `working` items, and delivery queue flushing.

use std::collections::HashSet;

use mt_host::host_spi::HostSessionState;
use mt_host::lock::LockOrRecover;
use mt_host::log::log;
use mt_host::mint_id;

use crate::delivery_queue::BotDeliveryKind;
use crate::types::{
    BotAutomationRunStatus, BotItem, BotItemAuthor, BotItemStatus, BotItemUpdate, BotStatus,
    BotWakeEvent,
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
    pub queued_item_ids: HashSet<String>,
}

pub(crate) fn is_orphaned_working_item(item: &BotItem, live: &LiveWork, session_busy: bool, now: u64) -> bool {
    item.status == BotItemStatus::Working
        && now.saturating_sub(item.updated_at) >= ORPHAN_GRACE_MS
        && !session_busy
        && !live.live_run_item_ids.contains(&item.id)
        && !live.queued_item_ids.contains(&item.id)
        && !item.updates.iter().rev().any(|u| u.text == ORPHAN_NOTE && now.saturating_sub(u.created_at) < ORPHAN_RETRY_MS)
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
        let (settled, notified_items) = {
            let mut inner = self.inner.lock_or_recover();
            let (mut settled, mut item_ids, mut auto_ids) = (0usize, Vec::new(), Vec::new());
            for run in inner.runs.iter_mut().filter(|r| r.status == BotAutomationRunStatus::Running) {
                run.status = BotAutomationRunStatus::Failed;
                run.error = Some(INTERRUPTED_RUN_ERROR.into());
                run.finished_at = Some(now);
                run.duration_ms = now.saturating_sub(run.started_at);
                settled += 1;
                if let Some(iid) = run.item_id.clone().filter(|id| !id.is_empty()) { item_ids.push(iid); }
                auto_ids.push(run.automation_id.clone());
            }
            if settled == 0 { return 0; }
            for auto in inner.automations.iter_mut().filter(|a| auto_ids.iter().any(|id| id == &a.id)) {
                auto.last_run_at = Some(now);
                auto.last_status = Some(BotAutomationRunStatus::Failed);
                auto.last_summary = Some(INTERRUPTED_RUN_ERROR.into());
                auto.updated_at = now;
            }
            let mut notified = 0usize;
            for item in inner.items.iter_mut().filter(|i| item_ids.iter().any(|id| id == &i.id)) {
                item.updates.push(note_update(INTERRUPTED_RUN_NOTE, now));
                notified += 1;
            }
            if let Err(e) = self.persist_automations_locked(&inner) { log("bots", "failed to persist recovered runs", Some(&e)); }
            if notified > 0 {
                if let Err(e) = self.persist_items_locked(&inner) { log("bots", "failed to persist item notes after recovery", Some(&e)); }
            }
            (settled, notified)
        };
        log("bots", &format!("recovered {settled} interrupted run(s), {notified_items} item note(s)"), None);
        self.emit_changed("runs_recovered");
        settled
    }

    pub fn sweep_orphaned_items(&self, now: u64) -> usize {
        self.sweep_orphaned_items_with(now, mt_host::host_spi::parent_session_state, mt_host::host_spi::send_prompt)
    }

    pub(crate) fn sweep_orphaned_items_with<P, S>(&self, now: u64, probe_state: P, send_fn: S) -> usize
    where P: Fn(&str) -> HostSessionState, S: Fn(&str, &str, &str) -> Result<(), String> {
        if !self.is_enabled() { return 0; }
        let candidates: Vec<(BotItem, String, String)> = {
            let inner = self.inner.lock_or_recover();
            let live = LiveWork {
                live_run_item_ids: inner.runs.iter().filter(|r| r.status == BotAutomationRunStatus::Running).filter_map(|r| r.item_id.clone()).collect(),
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
                if still_working && !queued {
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
        assert_eq!(svc.recover_after_restart(now), 1);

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
}
