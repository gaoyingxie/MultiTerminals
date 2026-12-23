//! Fixture store + backend helpers for tests and the headless smoke binary.
//!
//! The fixture is written through the real on-disk store layout
//! (`<data_dir>/bots/registry.json`, `items.json`, `automations.json`,
//! `triggers.json`) and loaded by a real `BotsService`, so tests exercise the
//! same JSON schema and service code paths as production.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use mt_plugin_bots::types::{
    BotAccentColor, BotAgent, BotAttachmentKind, BotAutomation, BotAutomationKind,
    BotAutomationRun, BotAutomationRunStatus, BotAutomationTrigger, BotItem, BotItemAttachment,
    BotItemAuthor, BotItemLink, BotItemLinkKind, BotItemPriority, BotItemQuestion, BotItemStatus,
    BotItemUpdate, BotLinkedProject, BotRecord, BotScheduleKind, BotSessionRecord,
    BotSessionSource, BotSnapshot, BotStatus, BotTrigger, BotTriggerAction, BotTriggerKind,
    BOTS_STORE_VERSION,
};
use mt_plugin_bots::usage_limit::BotItemWaitKind;
use mt_plugin_bots::workspaces;
use mt_plugin_bots::BotsService;

use crate::backend::{BotsBackend, ServiceBackend, SilentAutomationRunner};

static FIXTURE_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn temp_fixture_dir(label: &str) -> Result<PathBuf, String> {
    let seq = FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "mt-gpui-bots-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("create fixture dir: {e}"))?;
    Ok(dir)
}

fn fixture_bots(data_dir: &Path) -> Vec<BotRecord> {
    let bots_dir = data_dir.join("bots");
    let alpha_home = bots_dir.join("alpha-bot");
    let beta_home = bots_dir.join("beta-helper");
    let alpha_session = BotSessionRecord {
        id: "bsess_alpha".into(),
        bot_id: "bot_alpha".into(),
        title: "Main".into(),
        agent: BotAgent::Pi,
        session_id: "sess_alpha".into(),
        created_at: 1000,
        updated_at: 2000,
        source: BotSessionSource::Chat,
        title_auto: None,
        automation_id: None,
        archived: false,
        worker_id: None,
        worker_status: None,
        parent_session_id: None,
        worktree_path: None,
        cwd: None,
        extra: Default::default(),
    };
    let beta_session = BotSessionRecord {
        id: "bsess_beta".into(),
        bot_id: "bot_beta".into(),
        title: "Main".into(),
        agent: BotAgent::Claude,
        session_id: "sess_beta".into(),
        created_at: 1000,
        updated_at: 1000,
        source: BotSessionSource::Chat,
        title_auto: None,
        automation_id: None,
        archived: false,
        worker_id: None,
        worker_status: None,
        parent_session_id: None,
        worktree_path: None,
        cwd: None,
        extra: Default::default(),
    };
    let bots: Vec<BotRecord> = vec![
        BotRecord {
            id: "bot_beta".into(),
            name: "Second Helper".into(),
            folder: "beta-helper".into(),
            home_path: beta_home.to_string_lossy().into_owned(),
            role: "Release helper".into(),
            avatar: "mascot:B1".into(),
            accent_color: BotAccentColor::Green,
            status: BotStatus::Active,
            agent: BotAgent::Claude,
            provider: None,
            model: None,
            effort: None,
            permission: "acceptEdits".into(),
            linked_projects: vec![],
            sessions: vec![beta_session],
            active_session_id: Some("bsess_beta".into()),
            main_session_id: Some("bsess_beta".into()),
            auto_resume_on_limit: true,
            look_around: Default::default(),
            terminal_session_ids: vec![],
            imported_from: None,
            disabled_skills: vec![],
            created_at: 1000,
            updated_at: 1000,
            extra: Default::default(),
        },
        BotRecord {
            id: "bot_alpha".into(),
            name: "Alpha Bot".into(),
            folder: "alpha-bot".into(),
            home_path: alpha_home.to_string_lossy().into_owned(),
            role: "Code reviewer".into(),
            avatar: "mascot:A1".into(),
            accent_color: BotAccentColor::Blue,
            status: BotStatus::Active,
            agent: BotAgent::Pi,
            provider: Some("anthropic".into()),
            model: Some("claude-sonnet".into()),
            effort: Some("medium".into()),
            permission: "acceptEdits".into(),
            linked_projects: vec![BotLinkedProject {
                project_id: "proj_a".into(),
                name: "Alpha Project".into(),
                path: "C:/projects/alpha".into(),
            }],
            sessions: vec![alpha_session],
            active_session_id: Some("bsess_alpha".into()),
            main_session_id: Some("bsess_alpha".into()),
            auto_resume_on_limit: true,
            look_around: Default::default(),
            terminal_session_ids: vec![],
            imported_from: None,
            disabled_skills: vec![],
            created_at: 1000,
            updated_at: 2000,
            extra: Default::default(),
        },
    ];
    let mut bots: Vec<BotRecord> = bots.into_iter().rev().collect();
    // E2E-only reproduction fixture: mirrored orchestration worker Task
    // Threads plus live worker rows (seeded in workspace orchestration.json by
    // scripts/gpui-e2e-screenshots.ps1) must show each thread once in the sidebar.
    if std::env::var("MT_GPUI_E2E_FIXTURE_TASK_THREADS")
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false)
    {
        let task_session = |id: &str, title: &str, worker_id: &str, created_at: u64| {
            BotSessionRecord {
                id: id.into(),
                bot_id: "bot_alpha".into(),
                title: title.into(),
                title_auto: Some(false),
                agent: BotAgent::Pi,
                session_id: format!("conv-{worker_id}"),
                created_at,
                updated_at: created_at,
                source: BotSessionSource::Task,
                automation_id: None,
                archived: false,
                worker_id: Some(worker_id.into()),
                worker_status: Some("running".into()),
                parent_session_id: Some("sess_alpha".into()),
                worktree_path: None,
                cwd: std::env::var("MT_GPUI_E2E_FIXTURE_TASK_CWD")
                    .ok()
                    .filter(|value| !value.trim().is_empty()),
                extra: Default::default(),
            }
        };
        if let Some(alpha) = bots.iter_mut().find(|bot| bot.id == "bot_alpha") {
            alpha.sessions.push(BotSessionRecord {
                id: "bsess_dispatch".into(),
                bot_id: "bot_alpha".into(),
                title: "Bot Main Thread 任务分派".into(),
                title_auto: Some(false),
                agent: BotAgent::Pi,
                session_id: "sess_dispatch".into(),
                created_at: 1500,
                updated_at: 1600,
                source: BotSessionSource::Chat,
                automation_id: None,
                archived: false,
                worker_id: None,
                worker_status: None,
                parent_session_id: None,
                worktree_path: None,
                cwd: None,
                extra: Default::default(),
            });
            alpha.sessions.push(task_session(
                "orch-wrk-e2e-a",
                "Task: restore agent startup version info",
                "wrk-e2e-a",
                2000,
            ));
            alpha.sessions.push(task_session(
                "orch-wrk-e2e-b",
                "Task: fix Main title rename warning",
                "wrk-e2e-b",
                2500,
            ));
            // Legacy cancelled/stopped worker threads must be pruned/filtered
            // instead of lingering as duplicate-looking Task tabs.
            let mut cancelled = task_session(
                "orch-wrk-e2e-cancelled",
                "Task: cancelled worker must stay hidden",
                "wrk-e2e-cancelled",
                2800,
            );
            cancelled.worker_status = Some("cancelled".into());
            alpha.sessions.push(cancelled);
            let mut stopped = task_session(
                "orch-wrk-e2e-stopped",
                "Task: stopped worker must stay hidden",
                "wrk-e2e-stopped",
                2700,
            );
            stopped.worker_status = Some("stopped".into());
            stopped.archived = true;
            alpha.sessions.push(stopped);
        }
    }
    bots
}

fn e2e_fixture_working_on_requested() -> bool {
    std::env::var("MT_GPUI_E2E_FIXTURE_WORKING_ON")
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false)
}


fn fixture_items() -> Vec<BotItem> {
    let item = |id: &str, title: &str, status: BotItemStatus, priority: BotItemPriority, updated: u64| BotItem {
        id: id.into(),
        bot_id: "bot_alpha".into(),
        session_id: None,
        title: title.into(),
        description: format!("{title} description"),
        status,
        priority,
        question: None,
        owner_answer: None,
        answer_delivery: None,
        artifacts: vec![],
        updates: vec![],
        created_at: updated,
        updated_at: updated,
        resolved_at: None,
        source_bot_id: None,
        source_bot_name: None,
        wait_kind: None,
        wait_reason: None,
        resume_at: None,
        links: vec![],
        kind: Default::default(),
        snoozed_until: None,
        waiting_check_back_at: None,
        extra: Default::default(),
    };
    if e2e_fixture_working_on_requested() {
        let linked = |id: &str, title: &str, worker_id: &str, updated: u64| {
            let mut item = item(
                id,
                title,
                BotItemStatus::Working,
                BotItemPriority::Normal,
                updated,
            );
            item.links.push(BotItemLink {
                kind: BotItemLinkKind::Worker,
                r#ref: worker_id.into(),
                label: None,
                url: None,
                linked_at: updated,
            });
            item
        };
        return vec![
            linked(
                "item_e2e_work_a",
                "Orchestration worker chat tab blank",
                "wrk-e2e-a",
                4000,
            ),
            linked(
                "item_e2e_work_b",
                "Automations and Items page UI polish",
                "wrk-e2e-b",
                5000,
            ),
        ];
    }
    vec![
        item("item_need", "Need approval", BotItemStatus::NeedsYou, BotItemPriority::High, 300),
        item("item_work", "Build passing", BotItemStatus::Working, BotItemPriority::Normal, 200),
        item("item_done", "Done task", BotItemStatus::Done, BotItemPriority::Low, 100),
    ]
}

fn fixture_automations() -> Vec<BotAutomation> {
    vec![BotAutomation {
        id: "auto_1".into(),
        bot_id: "bot_alpha".into(),
        title: "Daily review".into(),
        prompt: "Review changes".into(),
        kind: BotAutomationKind::Standard,
        enabled: true,
        schedule_kind: BotScheduleKind::Cron,
        schedule_expr: "0 9 * * *".into(),
        last_run_at: Some(3000),
        next_run_at: Some(90_000_000),
        last_status: Some(BotAutomationRunStatus::Completed),
        last_summary: Some("All good".into()),
        created_at: 1000,
        updated_at: 1000,
        extra: Default::default(),
    }]
}

fn fixture_runs() -> Vec<BotAutomationRun> {
    let run = |id: &str, trigger: BotAutomationTrigger, status: BotAutomationRunStatus, started: u64| {
        BotAutomationRun {
            id: id.into(),
            automation_id: "auto_1".into(),
            bot_id: "bot_alpha".into(),
            trigger,
            status,
            started_at: started,
            finished_at: None,
            duration_ms: 5000,
            summary: Some("Summary".into()),
            error: None,
            session_id: None,
            item_id: None,
            attempts: 1,
            retried_reason: None,
            activity: vec!["read_file".into()],
            has_transcript: false,
            kind: None,
            extra: Default::default(),
        }
    };
    let sched_status = if e2e_fixture_working_on_requested() {
        BotAutomationRunStatus::Completed
    } else {
        BotAutomationRunStatus::Running
    };
    vec![
        run("run_sched", BotAutomationTrigger::Schedule, sched_status, 3000),
        run("run_manual", BotAutomationTrigger::Manual, BotAutomationRunStatus::Completed, 2000),
        run("run_catchup", BotAutomationTrigger::Catchup, BotAutomationRunStatus::Completed, 1000),
    ]
}

fn fixture_triggers() -> Vec<BotTrigger> {
    vec![BotTrigger {
        id: "trig_1".into(),
        bot_id: "bot_alpha".into(),
        title: "Watch unmerged worktrees".into(),
        kind: BotTriggerKind::UnmergedWorktree,
        enabled: true,
        project_path: Some("C:/projects/alpha".into()),
        glob_or_pattern: Some("mt-worker/".into()),
        prompt_template: "Review unmerged branches.".into(),
        action: BotTriggerAction::RunAutomation,
        cooldown_secs: 900,
        last_checked_at: None,
        last_fired_at: None,
        last_fingerprint: None,
        last_error: None,
        created_at: 1000,
        updated_at: 1000,
        extra: Default::default(),
    }]
}

/// E2E-only live workers paired with the `MT_GPUI_E2E_FIXTURE_WORKING_ON`
/// linked working items (`botItemId` set the same way `mt-orch spawn --item`
/// records it). Used by the real-window Working on dedupe screenshot.
pub fn fixture_working_on_workers() -> Vec<crate::forms::BotWorker> {
    let make = |id: &str, item_id: &str, title: &str, created_at: u64| {
        crate::forms::BotWorker {
            id: id.into(),
            bot_id: "bot_alpha".into(),
            bot_item_id: Some(item_id.into()),
            title: title.into(),
            status: "running".into(),
            waiting_approval: false,
            created_at,
            stalled: false,
            approval_tool: None,
            pending_question: None,
        }
    };
    vec![
        make(
            "wrk-e2e-a",
            "item_e2e_work_a",
            "Goal: fix orchestration worker chat tab blank",
            3000,
        ),
        make(
            "wrk-e2e-b",
            "item_e2e_work_b",
            "Goal: polish Automations and Items page UI",
            4000,
        ),
    ]
}

/// Dev-only E2E switch: seed the Bots fixture with realistic, long content
/// (mixed automation states, a failing run, items in every group) so the
/// Automations/Items screenshots exercise truncation, badges and empty states.
/// Unset for tests, smoke runs and every production launch.
fn e2e_bots_rich_requested() -> bool {
    std::env::var("MT_GPUI_E2E_BOTS_RICH")
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false)
}

const RICH_HOUR_MS: u64 = 3_600_000;
const RICH_DAY_MS: u64 = 24 * RICH_HOUR_MS;


/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for a UTC millisecond timestamp — the shape the
/// plugin store accepts for `snoozed_until`.
fn iso_utc_ms(ms: u64) -> String {
    let total_secs = (ms / 1_000) as i64;
    let millis = ms % 1_000;
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let (year, month, day) = mt_plugin_bots::cron::civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        secs_of_day / 3_600,
        (secs_of_day % 3_600) / 60,
        secs_of_day % 60
    )
}
fn rich_automations(now: u64) -> Vec<BotAutomation> {
    let auto = |id: &str,
                title: &str,
                prompt: &str,
                kind: BotAutomationKind,
                enabled: bool,
                schedule_kind: BotScheduleKind,
                schedule_expr: &str,
                last_run_at: Option<u64>,
                next_run_at: Option<u64>,
                last_status: Option<BotAutomationRunStatus>,
                last_summary: Option<&str>| BotAutomation {
        id: id.into(),
        bot_id: "bot_alpha".into(),
        title: title.into(),
        prompt: prompt.into(),
        kind,
        enabled,
        schedule_kind,
        schedule_expr: schedule_expr.into(),
        last_run_at,
        next_run_at,
        last_status,
        last_summary: last_summary.map(str::to_string),
        created_at: now - 30 * RICH_DAY_MS,
        updated_at: last_run_at.unwrap_or(now - 30 * RICH_DAY_MS),
        extra: Default::default(),
    };
    vec![
        auto(
            "auto_1",
            "Daily review",
            "Review yesterday's merged pull requests and report anything that still needs follow-up.",
            BotAutomationKind::Standard,
            true,
            BotScheduleKind::Cron,
            "0 9 * * *",
            Some(now - 3 * RICH_HOUR_MS),
            Some(now + 21 * RICH_HOUR_MS),
            Some(BotAutomationRunStatus::Completed),
            Some("Reviewed 4 PRs, no blockers."),
        ),
        auto(
            "auto_tidy",
            "Nightly Memory Tidy-up",
            "Consolidate the day's memory notes into MEMORY.md and drop duplicates.",
            BotAutomationKind::TidyUp,
            true,
            BotScheduleKind::Cron,
            "0 3 * * *",
            Some(now - 9 * RICH_HOUR_MS),
            Some(now + 15 * RICH_HOUR_MS),
            Some(BotAutomationRunStatus::Quiet),
            Some("Consolidated 3 memory notes."),
        ),
        auto(
            "auto_audit",
            "Weekly dependency audit",
            "Audit every dependency in the workspace: list outdated packages, known advisories, \
             and the ones that can be upgraded without breaking changes. Group the result by risk \
             and keep the summary under ten lines so it still fits in the daily digest.",
            BotAutomationKind::Standard,
            true,
            BotScheduleKind::Interval,
            "7d",
            Some(now - 26 * RICH_HOUR_MS),
            Some(now + 5 * RICH_DAY_MS),
            Some(BotAutomationRunStatus::Failed),
            Some("Advisory database unreachable."),
        ),
        auto(
            "auto_release",
            "Release notes draft",
            "Draft release notes from the commits merged since the last tag.",
            BotAutomationKind::Standard,
            false,
            BotScheduleKind::Once,
            "2026-01-01T09:00:00Z",
            None,
            None,
            None,
            None,
        ),
    ]
}

fn rich_runs(now: u64) -> Vec<BotAutomationRun> {
    let run = |id: &str,
               automation_id: &str,
               trigger: BotAutomationTrigger,
               status: BotAutomationRunStatus,
               started_at: u64,
               summary: Option<&str>,
               error: Option<&str>| BotAutomationRun {
        id: id.into(),
        automation_id: automation_id.into(),
        bot_id: "bot_alpha".into(),
        trigger,
        status,
        started_at,
        finished_at: Some(started_at + 5_000),
        duration_ms: 5_000,
        summary: summary.map(str::to_string),
        error: error.map(str::to_string),
        session_id: None,
        item_id: None,
        attempts: 1,
        retried_reason: None,
        activity: vec!["read_file".into(), "grep".into()],
        has_transcript: false,
        kind: None,
        extra: Default::default(),
    };
    vec![
        run(
            "run_sched",
            "auto_1",
            BotAutomationTrigger::Schedule,
            BotAutomationRunStatus::Completed,
            now - 3 * RICH_HOUR_MS,
            Some("Reviewed 4 PRs. Two need a follow-up comment, the rest are clean."),
            None,
        ),
        run(
            "run_tidy",
            "auto_tidy",
            BotAutomationTrigger::Schedule,
            BotAutomationRunStatus::Quiet,
            now - 9 * RICH_HOUR_MS,
            Some("NO_REPLY — nothing worth reporting."),
            None,
        ),
        run(
            "run_audit",
            "auto_audit",
            BotAutomationTrigger::Manual,
            BotAutomationRunStatus::Failed,
            now - 26 * RICH_HOUR_MS,
            None,
            Some("agent exited with code 1: rate limit exceeded while reading the advisory database"),
        ),
    ]
}

fn rich_items(now: u64) -> Vec<BotItem> {
    let item = |id: &str,
                title: &str,
                status: BotItemStatus,
                priority: BotItemPriority,
                updated: u64| BotItem {
        id: id.into(),
        bot_id: "bot_alpha".into(),
        session_id: None,
        title: title.into(),
        description: String::new(),
        status,
        priority,
        question: None,
        owner_answer: None,
        answer_delivery: None,
        artifacts: vec![],
        updates: vec![],
        created_at: updated - RICH_DAY_MS,
        updated_at: updated,
        resolved_at: None,
        source_bot_id: None,
        source_bot_name: None,
        wait_kind: None,
        wait_reason: None,
        resume_at: None,
        links: vec![],
        kind: Default::default(),
        snoozed_until: None,
        waiting_check_back_at: None,
        extra: Default::default(),
    };

    let mut need = item(
        "item_need",
        "Approve the billing service migration plan",
        BotItemStatus::NeedsYou,
        BotItemPriority::Urgent,
        now - 25 * 60_000,
    );
    need.description = "The migration rewrites the invoice ledger in place. I need a decision on \
                        the rollout order before I touch production data."
        .into();
    need.question = Some(BotItemQuestion {
        prompt: "Should I apply the migration on staging first, or run it directly against production?".into(),
        options: vec!["Staging first".into(), "Production now".into(), "Hold until Friday".into()],
    });
    need.links = vec![BotItemLink {
        kind: BotItemLinkKind::PullRequest,
        r#ref: "1284".into(),
        label: Some("Billing migration".into()),
        url: Some("https://example.com/acme/pull/1284".into()),
        linked_at: now - 40 * 60_000,
    }];

    let mut work = item(
        "item_work",
        "Refactor the retry queue to drop duplicate deliveries",
        BotItemStatus::Working,
        BotItemPriority::High,
        now - 2 * RICH_HOUR_MS,
    );
    work.description = "Duplicate deliveries happen when a worker retries after the queue \
                        already acked the message. Deduplicate on the delivery id before the \
                        retry path re-enqueues anything."
        .into();
    work.links = vec![BotItemLink {
        kind: BotItemLinkKind::Worker,
        r#ref: "wrk-e2e-a".into(),
        label: Some("Retry queue worker".into()),
        url: None,
        linked_at: now - 2 * RICH_HOUR_MS,
    }];
    work.artifacts = vec!["C:/projects/alpha/reports/retry-queue.md".into()];
    work.updates = vec![BotItemUpdate {
        id: "upd_1".into(),
        author: BotItemAuthor::Bot,
        text: "Added the dedupe guard and a regression test.".into(),
        status: None,
        created_at: now - 90 * 60_000,
        attachments: vec![BotItemAttachment {
            kind: BotAttachmentKind::File,
            name: "retry-queue-trace.log".into(),
            path: "C:/projects/alpha/logs/retry-queue-trace.log".into(),
            size: 4_096,
        }],
    }];

    let mut waiting = item(
        "item_wait",
        "Rotate the staging API key",
        BotItemStatus::Waiting,
        BotItemPriority::Normal,
        now - 5 * RICH_HOUR_MS,
    );
    waiting.description = "The staging key expires this week.".into();
    waiting.wait_kind = Some(BotItemWaitKind::Manual);
    waiting.wait_reason = Some("Blocked until the platform team rotates the staging key".into());
    waiting.resume_at = Some(now + 2 * RICH_DAY_MS);

    let mut planned = item(
        "item_plan",
        "Document the daemon reconnect flow",
        BotItemStatus::Planned,
        BotItemPriority::Low,
        now - 30 * RICH_HOUR_MS,
    );
    planned.description =
        "Write down what happens when the daemon restarts while a pane is attached.".into();

    let mut snoozed = item(
        "item_snooze",
        "Confirm the new rate-limit defaults",
        BotItemStatus::NeedsYou,
        BotItemPriority::Normal,
        now - 6 * RICH_HOUR_MS,
    );
    snoozed.description = "Snoozed until the afternoon standup.".into();
    snoozed.snoozed_until = Some(iso_utc_ms(now + 3 * RICH_HOUR_MS));

    let mut done = item(
        "item_done",
        "Ship the sidebar badge fix",
        BotItemStatus::Done,
        BotItemPriority::Low,
        now - 2 * RICH_DAY_MS,
    );
    done.description = "The badge showed the open count instead of the needs-you count.".into();
    done.owner_answer = Some("Looks good, ship it.".into());
    done.resolved_at = Some(now - 2 * RICH_DAY_MS);

    vec![need, work, waiting, planned, snoozed, done]
}

/// Write the fixture store into `data_dir` using the backend's JSON layout and
/// create each bot's home directory with SOUL.md / MEMORY.md / WORKSPACES.md.
pub fn write_fixture(data_dir: &Path) -> Result<(), String> {
    let bots_dir = data_dir.join("bots");
    std::fs::create_dir_all(&bots_dir).map_err(|e| format!("create bots dir: {e}"))?;
    let bots = fixture_bots(data_dir);
    for bot in &bots {
        let home = Path::new(&bot.home_path);
        std::fs::create_dir_all(home).map_err(|e| format!("create bot home: {e}"))?;
        std::fs::write(home.join("SOUL.md"), format!("# {}\n\n{} bot for tests.\n", bot.name, bot.role))
            .map_err(|e| format!("write SOUL.md: {e}"))?;
        std::fs::write(home.join("MEMORY.md"), format!("# Memory\n\nInitial note for {}.\n", bot.name))
            .map_err(|e| format!("write MEMORY.md: {e}"))?;
    }
    if let Some(alpha) = bots.iter().find(|b| b.id == "bot_alpha") {
        workspaces::set_purpose(
            Path::new(&alpha.home_path),
            "proj_a",
            "Keep builds green",
            "owner",
            1000,
        )?;
    }

    let registry = serde_json::json!({
        "version": BOTS_STORE_VERSION,
        "bots": serde_json::to_value(&bots).map_err(|e| e.to_string())?,
    });
    let rich = e2e_bots_rich_requested();
    let now = mt_plugin_bots::now_ms();
    let item_rows = if rich { rich_items(now) } else { fixture_items() };
    let automation_rows = if rich {
        rich_automations(now)
    } else {
        fixture_automations()
    };
    let run_rows = if rich { rich_runs(now) } else { fixture_runs() };
    let items = serde_json::json!({
        "version": BOTS_STORE_VERSION,
        "items": serde_json::to_value(item_rows).map_err(|e| e.to_string())?,
    });
    let automations = serde_json::json!({
        "version": BOTS_STORE_VERSION,
        "automations": serde_json::to_value(automation_rows).map_err(|e| e.to_string())?,
        "runs": serde_json::to_value(run_rows).map_err(|e| e.to_string())?,
    });
    let triggers = serde_json::json!({
        "version": BOTS_STORE_VERSION,
        "triggers": serde_json::to_value(fixture_triggers()).map_err(|e| e.to_string())?,
    });
    let write = |name: &str, value: &serde_json::Value| -> Result<(), String> {
        let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        std::fs::write(bots_dir.join(name), text).map_err(|e| format!("write {name}: {e}"))
    };
    write("registry.json", &registry)?;
    write("items.json", &items)?;
    write("automations.json", &automations)?;
    write("triggers.json", &triggers)?;
    Ok(())
}

/// Build a real `BotsService` loaded from a newly written fixture store.
pub fn try_fixture_service() -> Result<Arc<BotsService>, String> {
    let dir = temp_fixture_dir("fixture")?;
    write_fixture(&dir)?;
    Ok(BotsService::new_for_test(dir, Arc::new(SilentAutomationRunner)))
}

/// Direct-service backend over a freshly written fixture store.
pub fn try_fixture_backend() -> Result<ServiceBackend, String> {
    Ok(ServiceBackend::new(try_fixture_service()?))
}

/// Snapshot of a fresh fixture store (for pure state tests).
pub fn try_fixture_snapshot() -> Result<BotSnapshot, String> {
    try_fixture_backend()?.snapshot()
}

#[cfg(test)]
pub(crate) fn fixture_service() -> Arc<BotsService> {
    try_fixture_service().expect("write fixture store")
}

#[cfg(test)]
pub(crate) fn fixture_backend() -> ServiceBackend {
    ServiceBackend::new(fixture_service())
}

#[cfg(test)]
pub(crate) fn fixture_snapshot() -> BotSnapshot {
    fixture_backend().snapshot().expect("fixture snapshot")
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::actions::BotsAction;
    use crate::model::McpFormDraft;
    use crate::state::BotsUiState;
    use mt_plugin_bots::types::{BotAgent, BotTriggerKind};

    #[test]
    fn iso_utc_ms_formats_a_utc_timestamp_the_store_accepts() {
        // 2024-01-02T03:04:05.006Z
        assert_eq!(iso_utc_ms(1_704_164_645_006), "2024-01-02T03:04:05.006Z");
        assert_eq!(iso_utc_ms(0), "1970-01-01T00:00:00.000Z");
    }

    #[test]
    fn rich_fixture_covers_every_item_group_and_automation_state() {
        let now = 1_700_000_000_000;
        let items = rich_items(now);
        let mut state = BotsUiState::new(mt_plugin_bots::types::BotSnapshot {
            bots: vec![],
            items,
            automations: vec![],
            runs: vec![],
            templates: vec![],
            handoffs: vec![],
            queued_deliveries: vec![],
            usage_limits: vec![],
            suggestions: vec![],
            groups: vec![],
            triggers: vec![],
            memory_history: Default::default(),
            needs_you_count: 0,
        });
        state.selected_bot_id = Some("bot_alpha".into());
        let groups = state.grouped_items("bot_alpha", crate::model::BotItemFilter::All, now);
        let keys: Vec<&str> = groups.iter().map(|(key, _, _)| key.as_str()).collect();
        for expected in ["needs_you", "working", "waiting", "planned", "snoozed", "closed"] {
            assert!(keys.contains(&expected), "missing group {expected} in {keys:?}");
        }

        let automations = rich_automations(now);
        assert!(automations.iter().any(|a| a.enabled), "no enabled automation");
        assert!(automations.iter().any(|a| !a.enabled), "no paused automation");
        assert!(
            automations
                .iter()
                .any(|a| a.kind == BotAutomationKind::TidyUp),
            "no built-in tidy-up automation"
        );
        assert!(
            automations.iter().any(|a| a.prompt.chars().count() > 140),
            "no long prompt to exercise clamping"
        );

        let runs = rich_runs(now);
        assert!(
            runs.iter().any(|r| r.error.as_deref().is_some_and(|e| !e.is_empty())),
            "no failing run to render an error callout"
        );
    }

    fn run_with_followups(
        backend: &ServiceBackend,
        state: &mut BotsUiState,
        action: BotsAction,
    ) {
        let mut queue = state.run_sync(backend, action, 1000);
        while let Some(next) = queue.pop() {
            queue.extend(state.run_sync(backend, next, 1000));
        }
    }

    fn loaded_state() -> (ServiceBackend, BotsUiState) {
        let backend = fixture_backend();
        let snapshot = backend.snapshot().expect("snapshot");
        let mut state = BotsUiState::new(snapshot);
        run_with_followups(&backend, &mut state, BotsAction::Refresh);
        assert!(state.error.is_none(), "unexpected load error: {:?}", state.error);
        assert_eq!(state.selected_bot_id.as_deref(), Some("bot_alpha"));
        assert!(state.profile.is_some());
        (backend, state)
    }

    #[test]
    fn fixture_store_loads_through_real_service_and_exposes_files() {
        let backend = fixture_backend();
        let snapshot = backend.snapshot().expect("snapshot");
        assert_eq!(snapshot.bots.len(), 2);
        assert_eq!(snapshot.bots[0].id, "bot_alpha");
        assert_eq!(snapshot.bots[1].id, "bot_beta");
        assert_eq!(snapshot.items.len(), 3);
        assert_eq!(snapshot.automations.len(), 1);
        assert_eq!(snapshot.runs.len(), 3);
        assert_eq!(snapshot.triggers.len(), 1);
        assert_eq!(snapshot.needs_you_count, 1);

        let profile = backend.profile_read("bot_alpha").expect("profile");
        assert!(profile.soul.contains("Alpha Bot"));
        assert!(profile.memory.contains("Initial note"));
        let purposes = backend.workspace_purposes("bot_alpha").expect("purposes");
        assert_eq!(
            purposes.purpose("proj_a").map(|p| p.text.as_str()),
            Some("Keep builds green")
        );
    }

    #[test]
    fn state_action_pipeline_saves_profile_purpose_memory_and_task() {
        let (backend, mut state) = loaded_state();
        {
            let bundle = state.profile.as_mut().expect("profile bundle");
            bundle.draft.name = "Alpha Captain".into();
            bundle.draft.role = "Review captain".into();
            bundle.purpose_drafts.set("proj_a", "Ship reviewed releases".into());
        }
        let save_actions = state.profile_save_actions().expect("save actions");
        for action in save_actions {
            run_with_followups(&backend, &mut state, action);
        }
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(state.selected_bot().map(|b| b.name.as_str()), Some("Alpha Captain"));
        assert_eq!(
            state.profile.as_ref().map(|p| p.draft.name.as_str()),
            Some("Alpha Captain")
        );
        let purposes = backend.workspace_purposes("bot_alpha").expect("purposes");
        assert_eq!(
            purposes.purpose("proj_a").map(|p| p.text.as_str()),
            Some("Ship reviewed releases")
        );
        assert_eq!(
            purposes.purpose("proj_a").map(|p| p.source.as_str()),
            Some("owner")
        );

        let memory = state.memory_append_action("Smoke memory note").expect("memory action");
        run_with_followups(&backend, &mut state, memory);
        let profile = backend.profile_read("bot_alpha").expect("profile");
        assert!(profile.memory.contains("Smoke memory note"));

        let create_item = state
            .item_create_action("Smoke task", "Details", Some(mt_plugin_bots::types::BotItemPriority::High))
            .expect("item action");
        run_with_followups(&backend, &mut state, create_item);
        let item_id = state
            .snapshot
            .items
            .iter()
            .find(|i| i.title == "Smoke task")
            .map(|i| i.id.clone())
            .expect("created item");
        assert_eq!(state.needs_you_count(Some("bot_alpha"), 1000), 1);
        let answer = state.item_answer_action(&item_id, "Approved").expect("answer");
        run_with_followups(&backend, &mut state, answer);
        let done_action = state.item_status_action(&item_id, mt_plugin_bots::types::BotItemStatus::Done);
        run_with_followups(&backend, &mut state, done_action);
        let item = state
            .snapshot
            .items
            .iter()
            .find(|i| i.id == item_id)
            .expect("item after updates");
        assert_eq!(item.status, mt_plugin_bots::types::BotItemStatus::Done);
    }

    #[test]
    fn state_action_pipeline_handles_mcp_trigger_skill_and_observability() {
        let (backend, mut state) = loaded_state();
        state.mcp_form = McpFormDraft {
            name: "github".into(),
            transport: mt_plugin_bots::mcp_tools::BotMcpTransport::Stdio,
            command: "npx".into(),
            args: "-y @modelcontextprotocol/server-github".into(),
            ..Default::default()
        };
        let mcp_action = state.mcp_form_action().expect("mcp action");
        run_with_followups(&backend, &mut state, mcp_action);
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(backend.tools_list("bot_alpha").expect("tools").len(), 1);
        assert_eq!(state.mcp_servers.len(), 1);
        assert_eq!(state.mcp_servers[0].name, "github");

        state.trigger_form.title = "CI watch".into();
        state.trigger_form.prompt_template = "Triage failing CI".into();
        state.trigger_form.kind = BotTriggerKind::CiFailure;
        state.trigger_form.cooldown = "5m".into();
        let trigger_action = state.trigger_form_action().expect("trigger action");
        run_with_followups(&backend, &mut state, trigger_action);
        let triggers = backend.triggers_list(Some("bot_alpha")).expect("triggers");
        assert_eq!(triggers.len(), 2);
        assert!(triggers.iter().any(|t| t.title == "CI watch"));
        let new_trigger = triggers.iter().find(|t| t.title == "CI watch").unwrap();
        let toggle = state.trigger_toggle_action(new_trigger);
        run_with_followups(&backend, &mut state, toggle);
        let toggled = backend
            .triggers_list(Some("bot_alpha"))
            .unwrap()
            .into_iter()
            .find(|t| t.id == new_trigger.id)
            .unwrap();
        assert!(!toggled.enabled);
        run_with_followups(&backend, &mut state, BotsAction::DeleteTrigger { id: new_trigger.id.clone() });
        assert_eq!(backend.triggers_list(Some("bot_alpha")).unwrap().len(), 1);

        let skill_action = state
            .skill_form_action("smoke-skill", "# Smoke Skill\n\n## Rules\n- Be safe.\n")
            .expect("skill action");
        run_with_followups(&backend, &mut state, skill_action);
        assert!(state.skills.iter().any(|s| s.slug == "smoke-skill"));
        assert!(backend.skills_list("bot_alpha").unwrap().iter().any(|s| s.slug == "smoke-skill"));

        let obs = BotsAction::LoadObservability { days: Some(7) };
        run_with_followups(&backend, &mut state, obs);
        assert!(state.observability.is_some());
        assert!(state.observability_headline().is_some());
        run_with_followups(&backend, &mut state, BotsAction::AttachmentsGc { dry_run: true });
        assert!(state.gc_result.is_some());
    }

    #[test]
    fn state_action_pipeline_creates_pauses_and_deletes_bot() {
        let (backend, mut state) = loaded_state();
        let create = state.create_bot_action("Gamma Bot", BotAgent::Claude).expect("create action");
        run_with_followups(&backend, &mut state, create);
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(state.snapshot.bots.len(), 3);
        let new_id = state.selected_bot_id.clone().expect("selected new bot");
        assert_ne!(new_id, "bot_alpha");
        assert_eq!(state.selected_bot().map(|b| b.name.as_str()), Some("Gamma Bot"));

        let pause = BotsAction::SetBotStatus {
            bot_id: new_id.clone(),
            status: mt_plugin_bots::types::BotStatus::Paused,
        };
        run_with_followups(&backend, &mut state, pause);
        assert_eq!(
            state.selected_bot().map(|b| b.status),
            Some(mt_plugin_bots::types::BotStatus::Paused)
        );
        let delete = BotsAction::DeleteBot {
            bot_id: new_id,
            delete_files: false,
        };
        run_with_followups(&backend, &mut state, delete);
        assert_eq!(state.snapshot.bots.len(), 2);
        assert_eq!(state.selected_bot_id.as_deref(), Some("bot_alpha"));
        assert!(state.profile.is_some());
    }
}
