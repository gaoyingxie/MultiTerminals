//! Single source of truth for Bot thread, worker, and right-panel projections.
//!
//! Bot UI surfaces read from [`BotThreadProjection`]:
//! 1. Left sidebar (`panels.rs`): Task/Chat thread rows + unmirrored live workers.
//! 2. Title-bar Bot thread tab strip (`workspace_bar.rs` + `thread_tab.rs`):
//!    Main pinned leftmost, non-archived threads, opened history threads, and the active archived thread.
//! 3. Right panel `Activity` (`right_panel.rs`): active live workers + open items.
//! 4. Chat History picker (`state::bot_history_entries`): all visible threads.
//!
//! Every invariant lives in one place:
//! - Cancelled/stopped Task threads and cancelled/stopped workers are filtered
//!   once and can never reappear in any surface.
//! - Main Coordinator is always pinned first and is never closable.
//! - Worker status dot semantics, activity flags, and display titles are
//!   derived identically for all four surfaces.
//! - Linked item deduplication (`bot_item_id` or `BotItemLinkKind::Worker`)
//!   is defined once.

use std::collections::{BTreeMap, HashSet};

use mt_gpui_theme::GraphiteTheme;
use mt_plugin_bots::types::{
    BotItem, BotItemLinkKind, BotItemStatus, BotRecord, BotSessionRecord,
    BotSessionSource,
};

use crate::events::ThreadActivity;
use crate::forms::BotWorker;
use crate::model::{is_item_snoozed, sort_bot_items};
use crate::state::BotsUiState;

/// Unified status dot semantics shared by sidebar thread rows and title-bar tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadDotKind {
    /// Running worker or active streaming chat -> accent.
    Running,
    /// Worker waiting for answer / approval -> warn.
    Waiting,
    /// Worker completed / done -> ok.
    Completed,
    /// Worker failed -> danger.
    Failed,
    /// Chat / Main thread requires user attention -> danger.
    Attention,
    /// Idle / finished / interrupted / archived -> faint (or omitted on tabs).
    Idle,
}

/// One canonical, non-cancelled Bot thread projected for all four UI surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedBotThread {
    pub session: BotSessionRecord,
    /// Normalized display title (blank title falls back to `"Main"`).
    pub display_title: String,
    /// True only for the bot's resolved Main Coordinator thread.
    pub is_main: bool,
    /// True for Task threads (or threads carrying a worker status).
    pub is_task: bool,
    /// True for Automation threads.
    pub is_automation: bool,
    /// Main is never closable; every non-Main thread is closable.
    pub closable: bool,
    /// True when the thread belongs in the collapsed right-panel History group.
    pub is_history: bool,
    /// Live working / attention state for this thread.
    pub activity: ThreadActivity,
    /// Effective worker status (reconciled with live workers when available).
    pub worker_status: Option<String>,
    /// Unified status dot kind for all surfaces.
    pub dot: ThreadDotKind,
    /// True when this thread is the bot's resolved active (non-cancelled) thread.
    pub is_active: bool,
    /// True for completed/done Task threads and failed Task threads whose
    /// linked item is already resolved: they stay tucked in the Chat History
    /// picker unless active or kept open by the owner.
    pub hidden_by_default: bool,
}

/// Right-panel `Working on` projection: live workers + deduplicated open items.
#[derive(Debug, Clone, Default)]
pub struct BotWorkingOnProjection {
    pub active_workers: Vec<BotWorker>,
    pub open_items: Vec<BotItem>,
}
/// Complete single-source-of-truth projection for one Bot across all four views.
#[derive(Debug, Clone)]
pub struct BotThreadProjection {
    pub bot_id: String,
    /// Resolved active (non-cancelled) session record id, if any.
    pub active_session_id: Option<String>,
    /// All non-cancelled visible threads, Main pinned first.
    pub all_visible: Vec<ProjectedBotThread>,
    /// Left sidebar Task/Chat threads: non-archived visible threads, Main first.
    pub sidebar_threads: Vec<ProjectedBotThread>,
    /// Left sidebar standalone live workers (not mirrored by any Task thread).
    pub sidebar_workers: Vec<BotWorker>,
    /// Title-bar thread strip: Main leftmost, non-archived + active archived.
    pub tab_threads: Vec<ProjectedBotThread>,
    /// Right-panel `Working on` card: active workers + deduplicated open items.
    pub working_on: BotWorkingOnProjection,
}

impl BotThreadProjection {
    /// Build the unified projection for `bot_id` from `BotsUiState`.
    pub fn for_bot(state: &BotsUiState, bot_id: &str, now_ms: u64) -> Option<Self> {
        let bot = state.snapshot.bots.iter().find(|b| b.id == bot_id)?;
        Some(Self::from_parts(
            bot,
            &state.workers,
            &state.snapshot.items,
            &state.thread_activity,
            now_ms,
            &state.opened_history_threads,
        ))
    }

    /// Build the unified projection from explicit immutable inputs (pure function).
    pub fn from_parts(
        bot: &BotRecord,
        all_workers: &[BotWorker],
        all_items: &[BotItem],
        thread_activity: &BTreeMap<String, ThreadActivity>,
        now_ms: u64,
        opened_threads: &HashSet<String>,
    ) -> Self {
        let live_workers = filter_non_cancelled_workers(all_workers, &bot.id);
        let main_id = bot.main_session_id_resolved().map(str::to_string);

        // 1. Canonical visible (non-cancelled) sessions, Main pinned first.
        let mut visible_sessions: Vec<BotSessionRecord> = bot
            .sessions
            .iter()
            .filter(|s| !is_cancelled_task_session(s, &live_workers))
            .cloned()
            .collect();
        visible_sessions.sort_by(|a, b| {
            let a_main = is_main_id(main_id.as_deref(), a);
            let b_main = is_main_id(main_id.as_deref(), b);
            b_main
                .cmp(&a_main)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });

        // 2. Single active-session resolution across all four surfaces.
        let active_session_id = resolve_active_session_id(bot, &visible_sessions);

        // 3. Project every visible session once with unified title, flags, and dot.
        let all_visible: Vec<ProjectedBotThread> = visible_sessions
            .iter()
            .map(|session| {
                project_thread(
                    bot,
                    main_id.as_deref(),
                    active_session_id.as_deref(),
                    session,
                    &live_workers,
                    all_items,
                    thread_activity,
                )
            })
            .collect();

        // 4. Sidebar & title-bar strip: Main (pinned) + non-archived manual Chats +
        //    running/waiting/failed Tasks + whichever history thread is currently active.
        //    Completed/done Tasks stay tucked in the Chat History picker unless active,
        //    or once the owner has opened one (it stays open until closed) so switching
        //    to another tab never makes a tab silently disappear.
        let show_in_strip = |t: &ProjectedBotThread| -> bool {
            t.is_main || t.is_active
                || (!t.session.archived
                    && (opened_threads.contains(&t.session.id) || !t.hidden_by_default))
        };
        let sidebar_threads: Vec<ProjectedBotThread> =
            all_visible.iter().filter(|t| show_in_strip(t)).cloned().collect();

        // 5. Title-bar tab strip: Main leftmost, active history/completed threads after live ones.
        let mut tab_threads: Vec<ProjectedBotThread> =
            all_visible.iter().filter(|t| show_in_strip(t)).cloned().collect();
        tab_threads.sort_by(|a, b| {
            b.is_main
                .cmp(&a.is_main)
                .then_with(|| a.session.archived.cmp(&b.session.archived))
                .then_with(|| a.hidden_by_default.cmp(&b.hidden_by_default))
                .then_with(|| a.session.created_at.cmp(&b.session.created_at))
                .then_with(|| a.session.id.cmp(&b.session.id))
        });

        // 6. Sidebar standalone workers (capped at 4, omitting Task-mirrored ones).
        let sidebar_workers = project_sidebar_workers(bot, &live_workers);

        // 7. Right-panel Working on: active workers + deduplicated open items.
        let active_workers = project_active_workers(&live_workers);
        let open_items = project_open_items(all_items, &bot.id, &active_workers, now_ms);
        let working_on = BotWorkingOnProjection {
            active_workers,
            open_items,
        };

        Self {
            bot_id: bot.id.clone(),
            active_session_id,
            all_visible,
            sidebar_threads,
            sidebar_workers,
            tab_threads,
            working_on,
        }
    }

    /// Return the resolved active projected thread, if any.
    pub fn active_thread(&self) -> Option<&ProjectedBotThread> {
        let id = self.active_session_id.as_deref()?;
        self.all_visible.iter().find(|t| t.session.id == id)
    }

    /// Return the resolved active session record, if any.
    pub fn active_session(&self) -> Option<&BotSessionRecord> {
        self.active_thread().map(|t| &t.session)
    }
}

/// Cancelled/stopped worker statuses that must stay hidden across every surface.
pub fn is_cancelled_worker_status(status: &str) -> bool {
    let trimmed = status.trim();
    trimmed.eq_ignore_ascii_case("cancelled")
        || trimmed.eq_ignore_ascii_case("canceled")
        || trimmed.eq_ignore_ascii_case("stopped")
}

/// Terminal worker statuses whose Task threads belong in collapsed History.
pub fn is_finished_worker_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "done" | "failed" | "cancelled" | "canceled" | "interrupted" | "stopped"
    )
}

/// Worker statuses considered normally completed (`completed` / `done`), which
/// are hidden from the left sidebar and title-bar tab strip by default (while
/// remaining accessible in the Chat History picker or when active).
pub fn is_completed_worker_status(status: &str) -> bool {
    matches!(status.trim().to_ascii_lowercase().as_str(), "completed" | "done")
}

fn hidden_by_default_task_thread(
    bot_id: &str,
    session: &BotSessionRecord,
    is_task: bool,
    worker_status: Option<&str>,
    live_workers: &[BotWorker],
    all_items: &[BotItem],
) -> bool {
    if !is_task {
        return false;
    }
    if worker_status.is_some_and(is_completed_worker_status) {
        return true;
    }
    session.source == BotSessionSource::Task
        && worker_status.is_some_and(|s| s.trim().eq_ignore_ascii_case("failed"))
        && failed_task_has_resolved_item(bot_id, session, live_workers, all_items)
}

fn failed_task_has_resolved_item(
    bot_id: &str,
    session: &BotSessionRecord,
    live_workers: &[BotWorker],
    all_items: &[BotItem],
) -> bool {
    let is_failed = session.source == BotSessionSource::Task
        && session.worker_status.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case("failed"));
    if !is_failed { return false; }
    let worker = matching_worker_for_session(session, live_workers);
    all_items.iter().any(|item| {
        item.bot_id == bot_id && item.status.is_terminal() && (
            worker.is_some_and(|w| is_item_linked_to_worker(item, w))
            || session.worker_id.as_deref().is_some_and(|wid| item.links.iter().any(|l| l.kind == BotItemLinkKind::Worker && l.r#ref == wid))
        )
    })
}

/// True when a session belongs in the collapsed History group: archived
/// threads, plus Task threads whose worker already finished. Unknown worker
/// statuses stay active so nothing is hidden by accident.
pub fn is_history_session(session: &BotSessionRecord) -> bool {
    session.archived
        || session
            .worker_status
            .as_deref()
            .is_some_and(is_finished_worker_status)
}

/// Main Coordinator rows/tabs never render a close button and ignore
/// middle-click close; every Chat/Task/Automation thread row is closable.
pub fn session_is_closable(bot: &BotRecord, session: &BotSessionRecord) -> bool {
    !(bot.is_main_session(&session.id) || bot.is_main_session(&session.session_id))
}

/// Active (non-archived, non-cancelled) sessions ordered with Main pinned leftmost.
pub fn sorted_active_sessions(bot: &BotRecord) -> Vec<BotSessionRecord> {
    BotThreadProjection::from_parts(bot, &[], &[], &BTreeMap::new(), 0, &HashSet::new())
        .sidebar_threads
        .into_iter()
        .map(|t| t.session)
        .collect()
}

/// Normalized display title for a Bot thread across all surfaces.
pub fn normalized_thread_title(session: &BotSessionRecord) -> String {
    if session.title.trim().is_empty() {
        "Main".to_string()
    } else {
        session.title.clone()
    }
}

/// True when a Task/Chat session matches a worker id, task tab id (`orch-<id>`),
/// or conversation alias — never matching cancelled/stopped Task sessions.
pub fn session_matches_worker_or_thread(session: &BotSessionRecord, needle: &str) -> bool {
    let needle = needle.trim();
    if needle.is_empty() || session.is_cancelled_task() {
        return false;
    }
    let prefixed = format!("orch-{needle}");
    session.worker_id.as_deref() == Some(needle)
        || session.id == needle
        || session.id == prefixed
        || session.session_id == needle
}

/// Single linked-item deduplication rule: true when an open item is already
/// represented by a live worker via `bot_item_id` or a `BotItemLinkKind::Worker` link.
pub fn is_item_linked_to_worker(item: &BotItem, worker: &BotWorker) -> bool {
    worker.bot_item_id.as_deref() == Some(item.id.as_str())
        || item
            .links
            .iter()
            .any(|link| link.kind == BotItemLinkKind::Worker && link.r#ref == worker.id)
}

/// Compute unified [`ThreadDotKind`] for a thread from its source, worker status,
/// and live activity.
pub fn compute_thread_dot(
    is_task: bool,
    worker_status: Option<&str>,
    activity: &ThreadActivity,
) -> ThreadDotKind {
    if is_task {
        return match worker_status.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("running") => ThreadDotKind::Running,
            Some("waiting_answer" | "waiting" | "waiting_approval") => ThreadDotKind::Waiting,
            Some("completed" | "done") => ThreadDotKind::Completed,
            Some("failed") => ThreadDotKind::Failed,
            Some("cancelled" | "canceled" | "interrupted" | "stopped") => ThreadDotKind::Idle,
            _ if activity.attention => ThreadDotKind::Waiting,
            _ if activity.working => ThreadDotKind::Running,
            _ => ThreadDotKind::Idle,
        };
    }
    if activity.attention {
        ThreadDotKind::Attention
    } else if activity.working {
        ThreadDotKind::Running
    } else {
        ThreadDotKind::Idle
    }
}

/// Map a [`ThreadDotKind`] to its Graphite theme color.
///
/// - `always_show`: true for sidebar fixed-dot slots (idle renders faint, or `ok`
///   when `active_online` is true for a non-task row); false for title-bar chips
///   and right-panel rows where idle non-task rows omit the dot.
/// - `quiet_history`: when true (collapsed History rows in right panel), finished
///   non-live dots render in muted faint so live rows stand out.
pub fn thread_dot_hsla(
    theme: GraphiteTheme,
    dot: ThreadDotKind,
    is_task: bool,
    active_online: bool,
    always_show: bool,
    quiet_history: bool,
) -> Option<gpui::Hsla> {
    if quiet_history {
        return match dot {
            ThreadDotKind::Running => Some(theme.accent.to_hsla()),
            ThreadDotKind::Waiting => Some(theme.warn.to_hsla()),
            _ => Some(theme.fg_faint.to_hsla().opacity(0.7)),
        };
    }
    match dot {
        ThreadDotKind::Running => Some(theme.accent.to_hsla()),
        ThreadDotKind::Waiting => Some(theme.warn.to_hsla()),
        ThreadDotKind::Completed => Some(theme.ok.to_hsla()),
        ThreadDotKind::Failed => Some(theme.danger.to_hsla()),
        ThreadDotKind::Attention => Some(theme.danger.to_hsla()),
        ThreadDotKind::Idle => {
            if !is_task && active_online {
                Some(theme.ok.to_hsla())
            } else if is_task || always_show {
                Some(theme.fg_faint.to_hsla())
            } else {
                None
            }
        }
    }
}

/// Filter workers for one bot, always excluding cancelled/stopped workers.
pub fn filter_non_cancelled_workers(workers: &[BotWorker], bot_id: &str) -> Vec<BotWorker> {
    workers
        .iter()
        .filter(|w| w.bot_id == bot_id && !is_cancelled_worker_status(&w.status))
        .cloned()
        .collect()
}

/// Active workers shown in the right panel `Working on` card.
pub fn project_active_workers(bot_workers: &[BotWorker]) -> Vec<BotWorker> {
    bot_workers
        .iter()
        .filter(|w| {
            !is_cancelled_worker_status(&w.status)
                && (w.status == "running" || w.status == "waiting_answer" || w.waiting_approval)
        })
        .cloned()
        .collect()
}

/// Open item-ledger entries shown in the activity sidebar, excluding items
/// already represented by a live worker through [`is_item_linked_to_worker`].
pub fn project_open_items(
    all_items: &[BotItem],
    bot_id: &str,
    active_workers: &[BotWorker],
    now_ms: u64,
) -> Vec<BotItem> {
    let items: Vec<BotItem> = all_items
        .iter()
        .filter(|item| {
            item.bot_id == bot_id
                && matches!(
                    item.status,
                    BotItemStatus::Working | BotItemStatus::Waiting | BotItemStatus::Planned
                )
                && !is_item_snoozed(item, now_ms)
                && !active_workers
                    .iter()
                    .any(|worker| is_item_linked_to_worker(item, worker))
        })
        .cloned()
        .collect();
    sort_bot_items(&items)
}

fn sidebar_worker_rank(worker: &BotWorker) -> u8 {
    match worker.status.as_str() {
        "waiting_answer" => 0,
        "running" if worker.waiting_approval => 1,
        "running" => 2,
        _ => 3,
    }
}

/// Standalone sidebar live workers for one bot (capped at 4), omitting workers
/// already represented by any Task thread (active or archived/closed) so a
/// closed Task thread is never resurrected as a sidebar worker row.
pub fn project_sidebar_workers(bot: &BotRecord, bot_workers: &[BotWorker]) -> Vec<BotWorker> {
    if bot.sessions.is_empty() {
        return Vec::new();
    }
    let mut workers: Vec<BotWorker> = bot_workers
        .iter()
        .filter(|worker| {
            worker.bot_id == bot.id
                && !is_cancelled_worker_status(&worker.status)
                && matches!(
                    worker.status.as_str(),
                    "running" | "waiting_answer" | "interrupted"
                )
                && !bot.sessions.iter().any(|session| {
                    session.source == BotSessionSource::Task
                        && (session.worker_id.as_deref() == Some(worker.id.as_str())
                            || session.id == worker.id
                            || session.id == format!("orch-{}", worker.id))
                })
        })
        .cloned()
        .collect();
    workers.sort_by(|a, b| {
        sidebar_worker_rank(a)
            .cmp(&sidebar_worker_rank(b))
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    workers.truncate(4);
    workers
}

fn is_main_id(main_id: Option<&str>, session: &BotSessionRecord) -> bool {
    main_id.is_some_and(|m| session.id == m || session.session_id == m)
}

fn is_cancelled_task_session(session: &BotSessionRecord, live_workers: &[BotWorker]) -> bool {
    if session.is_cancelled_task() {
        return true;
    }
    if session.source == BotSessionSource::Task {
        if let Some(worker) = matching_worker_for_session(session, live_workers) {
            if is_cancelled_worker_status(&worker.status) {
                return true;
            }
        }
    }
    false
}

fn matching_worker_for_session<'a>(
    session: &BotSessionRecord,
    workers: &'a [BotWorker],
) -> Option<&'a BotWorker> {
    workers.iter().find(|worker| {
        session.worker_id.as_deref() == Some(worker.id.as_str())
            || session.id == worker.id
            || session.id == format!("orch-{}", worker.id)
    })
}

fn resolve_active_session_id(
    bot: &BotRecord,
    visible_sessions: &[BotSessionRecord],
) -> Option<String> {
    if let Some(active) = bot.active_session_id.as_deref() {
        if let Some(found) = visible_sessions
            .iter()
            .find(|s| s.id == active || s.session_id == active)
        {
            return Some(found.id.clone());
        }
    }
    visible_sessions.first().map(|s| s.id.clone())
}

fn lookup_thread_activity(
    thread_activity: &BTreeMap<String, ThreadActivity>,
    session: &BotSessionRecord,
) -> ThreadActivity {
    thread_activity
        .get(&session.id)
        .or_else(|| thread_activity.get(&session.session_id))
        .cloned()
        .unwrap_or_default()
}

fn project_thread(
    bot: &BotRecord,
    main_id: Option<&str>,
    active_session_id: Option<&str>,
    session: &BotSessionRecord,
    live_workers: &[BotWorker],
    all_items: &[BotItem],
    thread_activity: &BTreeMap<String, ThreadActivity>,
) -> ProjectedBotThread {
    let is_main = !session.archived && (is_main_id(main_id, session) || bot.is_main_session(&session.id) || bot.is_main_session(&session.session_id));
    let worker_status = session.worker_status.clone().or_else(|| {
        (session.source == BotSessionSource::Task)
            .then(|| matching_worker_for_session(session, live_workers).map(|w| w.status.clone()))
            .flatten()
    });
    let is_task = session.source == BotSessionSource::Task || worker_status.is_some();
    let is_automation = session.source == BotSessionSource::Automation;
    let activity = lookup_thread_activity(thread_activity, session);
    let dot = compute_thread_dot(is_task, worker_status.as_deref(), &activity);
    let is_history = session.archived
        || worker_status
            .as_deref()
            .is_some_and(is_finished_worker_status);
    let is_active = active_session_id == Some(session.id.as_str());
    let hidden_by_default = hidden_by_default_task_thread(
        &bot.id,
        session,
        is_task,
        worker_status.as_deref(),
        live_workers,
        all_items,
    );

    ProjectedBotThread {
        session: session.clone(),
        display_title: normalized_thread_title(session),
        is_main,
        is_task,
        is_automation,
        closable: !is_main,
        is_history,
        activity,
        worker_status,
        dot,
        is_active,
        hidden_by_default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headless::fixture_snapshot;
    use mt_plugin_bots::types::{BotAgent, BotItemLink, BotItemPriority};

    fn make_session(
        id: &str,
        title: &str,
        source: BotSessionSource,
        archived: bool,
        worker_id: Option<&str>,
        worker_status: Option<&str>,
        updated_at: u64,
    ) -> BotSessionRecord {
        BotSessionRecord {
            id: id.into(),
            bot_id: "bot_alpha".into(),
            title: title.into(),
            agent: BotAgent::Pi,
            session_id: format!("conv-{id}"),
            created_at: updated_at,
            updated_at,
            source,
            title_auto: None,
            automation_id: None,
            archived,
            worker_id: worker_id.map(str::to_string),
            worker_status: worker_status.map(str::to_string),
            parent_session_id: None,
            worktree_path: None,
            cwd: None,
            extra: Default::default(),
        }
    }

    fn make_worker(id: &str, status: &str, bot_item_id: Option<&str>) -> BotWorker {
        BotWorker {
            id: id.into(),
            bot_id: "bot_alpha".into(),
            bot_item_id: bot_item_id.map(str::to_string),
            title: format!("Worker {id}"),
            status: status.into(),
            waiting_approval: false,
            created_at: 100,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        }
    }

    fn make_item(id: &str, status: BotItemStatus, worker_link: Option<&str>) -> BotItem {
        BotItem {
            id: id.into(),
            bot_id: "bot_alpha".into(),
            session_id: None,
            title: format!("Item {id}"),
            description: String::new(),
            status,
            priority: BotItemPriority::Normal,
            question: None,
            owner_answer: None,
            answer_delivery: None,
            artifacts: vec![],
            updates: vec![],
            created_at: 10,
            updated_at: 10,
            resolved_at: None,
            source_bot_id: None,
            source_bot_name: None,
            wait_kind: None,
            wait_reason: None,
            resume_at: None,
            links: worker_link
                .map(|r| {
                    vec![BotItemLink {
                        kind: BotItemLinkKind::Worker,
                        r#ref: r.into(),
                        label: None,
                        url: None,
                        linked_at: 0,
                    }]
                })
                .unwrap_or_default(),
            kind: Default::default(),
            snoozed_until: None,
            waiting_check_back_at: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn four_views_share_identical_filtering_main_pinning_titles_dots_and_dedupe() {
        let mut state = BotsUiState::new(fixture_snapshot());
        let bot = state
            .snapshot
            .bots
            .iter_mut()
            .find(|b| b.id == "bot_alpha")
            .unwrap();
        // Blank title on Main normalizes to "Main" across all surfaces.
        bot.sessions[0].title = "   ".into();
        let main_id = bot.sessions[0].id.clone();
        bot.sessions.extend([
            make_session("chat-1", "Design chat", BotSessionSource::Chat, false, None, None, 20),
            make_session(
                "orch-wrk-run",
                "Task: build",
                BotSessionSource::Task,
                false,
                Some("wrk-run"),
                Some("running"),
                30,
            ),
            make_session(
                "orch-wrk-done",
                "Task: done",
                BotSessionSource::Task,
                false,
                Some("wrk-done"),
                Some("done"),
                40,
            ),
            make_session(
                "orch-wrk-cancel",
                "Task: cancelled",
                BotSessionSource::Task,
                false,
                Some("wrk-cancel"),
                Some("cancelled"),
                50,
            ),
            make_session(
                "orch-wrk-stop",
                "Task: stopped",
                BotSessionSource::Task,
                true,
                Some("wrk-stop"),
                Some("stopped"),
                60,
            ),
            make_session("chat-arch", "Archived chat", BotSessionSource::Chat, true, None, None, 15),
        ]);
        // Active session pointing to cancelled task must safely fall back to Main.
        bot.active_session_id = Some("orch-wrk-cancel".into());

        state.snapshot.items = vec![
            make_item("item-direct", BotItemStatus::Working, None),
            make_item("item-link", BotItemStatus::Working, Some("wrk-standalone")),
            make_item("item-free", BotItemStatus::Planned, None),
        ];
        state.set_workers(vec![
            make_worker("wrk-run", "running", Some("item-direct")),
            make_worker("wrk-standalone", "waiting_answer", None),
            make_worker("wrk-cancel", "cancelled", Some("item-free")),
        ]);
        state.set_thread_activity("bot_alpha", "chat-1", false, true);

        let proj = BotThreadProjection::for_bot(&state, "bot_alpha", 1000).unwrap();

        // 1. Active session falls back to Main, never cancelled task.
        assert_eq!(proj.active_session_id.as_deref(), Some(main_id.as_str()));

        // 2. Cancelled & stopped threads are absent from EVERY surface.
        for bad in ["orch-wrk-cancel", "orch-wrk-stop"] {
            assert!(proj.all_visible.iter().all(|t| t.session.id != bad));
            assert!(proj.sidebar_threads.iter().all(|t| t.session.id != bad));
            assert!(proj.tab_threads.iter().all(|t| t.session.id != bad));
        }

        // 3. Main is pinned first, normalized to "Main", and never closable everywhere.
        for list in [&proj.sidebar_threads, &proj.tab_threads] {
            assert_eq!(list[0].session.id, main_id);
            assert!(list[0].is_main);
            assert!(!list[0].closable);
            assert_eq!(list[0].display_title, "Main");
        }

        // 4. Status dots & activity agree identically across sidebar, tabs, and all_visible.
        let find_dot = |list: &[ProjectedBotThread], id: &str| {
            list.iter().find(|t| t.session.id == id).map(|t| t.dot)
        };
        assert_eq!(find_dot(&proj.sidebar_threads, "orch-wrk-run"), Some(ThreadDotKind::Running));
        assert_eq!(find_dot(&proj.tab_threads, "orch-wrk-run"), Some(ThreadDotKind::Running));
        assert_eq!(find_dot(&proj.all_visible, "orch-wrk-run"), Some(ThreadDotKind::Running));

        assert_eq!(find_dot(&proj.sidebar_threads, "orch-wrk-done"), None);
        assert_eq!(find_dot(&proj.tab_threads, "orch-wrk-done"), None);
        assert_eq!(find_dot(&proj.all_visible, "orch-wrk-done"), Some(ThreadDotKind::Completed));

        assert_eq!(find_dot(&proj.sidebar_threads, "chat-1"), Some(ThreadDotKind::Attention));
        assert_eq!(find_dot(&proj.tab_threads, "chat-1"), Some(ThreadDotKind::Attention));
        assert_eq!(find_dot(&proj.all_visible, "chat-1"), Some(ThreadDotKind::Attention));

        // 5. History source (`all_visible`) NEVER includes cancelled/stopped tasks.
        // Visible sessions = Main, chat-1, orch-wrk-run + orch-wrk-done, chat-arch = 5.
        assert_eq!(proj.all_visible.len(), 5);
        assert!(proj
            .all_visible
            .iter()
            .filter(|t| t.is_history)
            .any(|t| t.session.id == "orch-wrk-done"));
        assert!(proj
            .all_visible
            .iter()
            .filter(|t| t.is_history)
            .any(|t| t.session.id == "chat-arch"));
        // 6. Working on: active workers exclude cancelled; linked items deduped via BOTH bot_item_id and Worker link.
        let worker_ids: Vec<&str> = proj
            .working_on
            .active_workers
            .iter()
            .map(|w| w.id.as_str())
            .collect();
        assert_eq!(worker_ids, vec!["wrk-run", "wrk-standalone"]);
        let open_ids: Vec<&str> = proj
            .working_on
            .open_items
            .iter()
            .map(|i| i.id.as_str())
            .collect();
        assert_eq!(open_ids, vec!["item-free"]);

        // 7. Sidebar workers omit `wrk-run` (mirrored by Task thread) and keep `wrk-standalone`.
        let sb_worker_ids: Vec<&str> = proj.sidebar_workers.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(sb_worker_ids, vec!["wrk-standalone"]);
    }

    #[test]
    fn completed_task_hidden_from_sidebar_and_tabs_unless_active_and_stays_in_history() {
        let mut state = BotsUiState::new(fixture_snapshot());
        let main_id = {
            let bot = state.snapshot.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
            let main = bot.sessions[0].id.clone();
            bot.sessions.extend([
                make_session("chat-1", "Design chat", BotSessionSource::Chat, false, None, None, 20),
                make_session("orch-run", "Task: run", BotSessionSource::Task, false, Some("w-run"), Some("running"), 30),
                make_session("orch-wait", "Task: wait", BotSessionSource::Task, false, Some("w-wait"), Some("waiting_answer"), 35),
                make_session("orch-fail", "Task: fail", BotSessionSource::Task, false, Some("w-fail"), Some("failed"), 38),
                make_session("orch-done", "Task: done", BotSessionSource::Task, false, Some("w-done"), Some("completed"), 40),
            ]);
            bot.active_session_id = Some(main.clone());
            main
        };

        let proj = BotThreadProjection::for_bot(&state, "bot_alpha", 1000).unwrap();
        let sb: Vec<&str> = proj.sidebar_threads.iter().map(|t| t.session.id.as_str()).collect();
        let tb: Vec<&str> = proj.tab_threads.iter().map(|t| t.session.id.as_str()).collect();
        let hist: Vec<&str> = proj
            .all_visible
            .iter()
            .filter(|t| t.is_history)
            .map(|t| t.session.id.as_str())
            .collect();

        // Main + manual chat + running/waiting/failed Tasks stay in sidebar & tabs; completed does not.
        for kept in [main_id.as_str(), "chat-1", "orch-run", "orch-wait", "orch-fail"] {
            assert!(sb.contains(&kept), "sidebar should keep {kept}");
            assert!(tb.contains(&kept), "tabs should keep {kept}");
        }
        assert!(!sb.contains(&"orch-done"), "completed task hidden from sidebar by default");
        assert!(!tb.contains(&"orch-done"), "completed task hidden from tabs by default");
        assert!(hist.contains(&"orch-done"), "completed task stays in the chat History picker");

        // Actively opening the completed Task from History surfaces it in sidebar & tabs while active.
        state.snapshot.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap().active_session_id =
            Some("orch-done".into());
        let active_proj = BotThreadProjection::for_bot(&state, "bot_alpha", 1000).unwrap();
        assert!(active_proj.sidebar_threads.iter().any(|t| t.session.id == "orch-done" && t.is_active));
        assert!(active_proj.tab_threads.iter().any(|t| t.session.id == "orch-done" && t.is_active));
        assert!(active_proj
            .all_visible
            .iter()
            .any(|t| t.session.id == "orch-done" && t.is_history));
    }

    #[test]
    fn thread_dot_hsla_matches_across_thread_surfaces_for_all_states() {
        let theme = GraphiteTheme::dark();
        let idle = ThreadActivity::default();
        let cases = [
            (true, Some("running"), idle.clone(), ThreadDotKind::Running, theme.accent.to_hsla()),
            (true, Some("waiting_answer"), idle.clone(), ThreadDotKind::Waiting, theme.warn.to_hsla()),
            (true, Some("waiting"), idle.clone(), ThreadDotKind::Waiting, theme.warn.to_hsla()),
            (true, Some("waiting_approval"), idle.clone(), ThreadDotKind::Waiting, theme.warn.to_hsla()),
            (true, Some("completed"), idle.clone(), ThreadDotKind::Completed, theme.ok.to_hsla()),
            (true, Some("done"), idle.clone(), ThreadDotKind::Completed, theme.ok.to_hsla()),
            (true, Some("failed"), idle.clone(), ThreadDotKind::Failed, theme.danger.to_hsla()),
            (false, None, ThreadActivity { working: true, attention: false }, ThreadDotKind::Running, theme.accent.to_hsla()),
            (false, None, ThreadActivity { working: false, attention: true }, ThreadDotKind::Attention, theme.danger.to_hsla()),
        ];
        for (is_task, status, activity, expected_dot, expected_color) in cases {
            let dot = compute_thread_dot(is_task, status, &activity);
            assert_eq!(dot, expected_dot, "status={status:?}");
            let sidebar = thread_dot_hsla(theme, dot, is_task, false, true, false);
            let titlebar = thread_dot_hsla(theme, dot, is_task, false, false, false);
            let right_active = thread_dot_hsla(theme, dot, is_task, false, false, false);
            assert_eq!(sidebar, Some(expected_color));
            assert_eq!(titlebar, Some(expected_color));
            assert_eq!(right_active, Some(expected_color));
        }
    }

    #[test]
    fn failed_task_moves_to_history_when_linked_item_resolves_or_thread_archives() {
        let mut state = BotsUiState::new(fixture_snapshot());
        {
            let bot = state.snapshot.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
            bot.sessions.extend([
                make_session("orch-fail-open", "Task: still open", BotSessionSource::Task, false, Some("w-fail-open"), Some("failed"), 30),
                make_session("orch-fail-done", "Task: item done", BotSessionSource::Task, false, Some("w-fail-done"), Some("failed"), 35),
                make_session("orch-fail-canceled", "Task: item canceled", BotSessionSource::Task, false, Some("w-fail-canceled"), Some("failed"), 40),
                make_session("orch-fail-archived", "Task: archived", BotSessionSource::Task, true, Some("w-fail-archived"), Some("failed"), 45),
            ]);
        }
        state.snapshot.items = vec![
            make_item("item-open", BotItemStatus::Working, Some("w-fail-open")),
            make_item("item-done", BotItemStatus::Done, Some("w-fail-done")),
            make_item("item-canceled", BotItemStatus::Canceled, Some("w-fail-canceled")),
        ];
        state.set_workers(vec![
            make_worker("w-fail-open", "failed", Some("item-open")),
            make_worker("w-fail-done", "failed", Some("item-done")),
            make_worker("w-fail-canceled", "failed", Some("item-canceled")),
        ]);
        let proj = BotThreadProjection::for_bot(&state, "bot_alpha", 1000).unwrap();
        let sidebar: Vec<&str> = proj.sidebar_threads.iter().map(|t| t.session.id.as_str()).collect();
        let tabs: Vec<&str> = proj.tab_threads.iter().map(|t| t.session.id.as_str()).collect();
        assert!(sidebar.contains(&"orch-fail-open"), "failed task with open item stays pinned");
        assert!(tabs.contains(&"orch-fail-open"));
        for hidden in ["orch-fail-done", "orch-fail-canceled", "orch-fail-archived"] {
            assert!(!sidebar.contains(&hidden), "resolved/archived failed task should leave sidebar: {hidden}");
            assert!(!tabs.contains(&hidden), "resolved/archived failed task should leave tabs: {hidden}");
            let row = proj.all_visible.iter().find(|t| t.session.id == hidden).expect("kept in history");
            assert!(row.is_history, "history remains traceable for {hidden}");
            assert_eq!(row.dot, ThreadDotKind::Failed);
        }
    }

    #[test]
    fn reset_main_with_archived_same_title_and_task_child_projects_single_active_main() {
        let mut state = BotsUiState::new(fixture_snapshot());
        let new_main_id;
        let old_main_id = "bsess_old_main".to_string();
        let task_id = "orch-wrk-task-child".to_string();
        {
            let bot = state.snapshot.bots.iter_mut().find(|b| b.id == "bot_alpha").unwrap();
            let mut old = make_session("bsess_old_main", "Main", BotSessionSource::Chat, true, None, None, 90);
            old.created_at = 10;
            old.updated_at = 90;
            let mut new = make_session("bsess_new_main", "Main", BotSessionSource::Chat, false, None, None, 100);
            new.created_at = 100;
            new_main_id = new.id.clone();
            let mut task = make_session(
                &task_id,
                "修复 MultiTerminals GPUI 聊天页",
                BotSessionSource::Task,
                false,
                Some("wrk-task-child"),
                Some("running"),
                80,
            );
            task.created_at = 80;
            task.parent_session_id = Some("sess-bsess_old_main".into());
            bot.sessions = vec![old, new, task];
            bot.main_session_id = Some(new_main_id.clone());
            bot.active_session_id = Some(new_main_id.clone());
        }
        let bot = state.selected_bot().unwrap().clone();
        assert_eq!(bot.main_session_id_resolved(), Some(new_main_id.as_str()));
        assert_eq!(bot.main_session().map(|s| s.id.as_str()), Some(new_main_id.as_str()));
        let proj = BotThreadProjection::for_bot(&state, "bot_alpha", 1000).unwrap();
        let sidebar: Vec<&str> = proj.sidebar_threads.iter().map(|t| t.session.id.as_str()).collect();
        let tabs: Vec<&str> = proj.tab_threads.iter().map(|t| t.session.id.as_str()).collect();
        assert_eq!(sidebar, vec![new_main_id.as_str(), task_id.as_str()]);
        assert_eq!(tabs, vec![new_main_id.as_str(), task_id.as_str()]);
        assert_eq!(proj.active_session_id.as_deref(), Some(new_main_id.as_str()));
        assert!(proj.sidebar_threads[0].is_main);
        assert_eq!(proj.sidebar_threads[1].display_title, "修复 MultiTerminals GPUI 聊天页");
        assert!(proj.tab_threads.iter().all(|t| t.session.id != old_main_id));
        let archived = proj
            .all_visible
            .iter()
            .find(|t| t.session.id == old_main_id)
            .expect("archived old Main stays in history source");
        assert!(archived.session.archived);
        assert!(archived.is_history);
        assert!(!archived.is_main);
        let history = state.bot_history_entries("bot_alpha", 1000);
        assert!(history.iter().any(|e| e.thread_id == old_main_id && e.archived));
    }
}
