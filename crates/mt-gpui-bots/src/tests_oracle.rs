//! Ported 0.9.9 TypeScript pure-logic oracle tests for `mt-gpui-bots`.
//!
//! Sources (old oracle at `tests/`):
//! - `test-bots-avatar.ts` (remaining gaps beyond `model::avatar::tests`)
//! - `test-bots-model.ts` (all scenarios/assertions not already covered in `model::*`)
//! - `test-bots-observability-model.ts` (remaining edge cases)
//! - `test-bots-skills-mcp-model.ts` (remaining edge cases & full fixture queries)
//! - `test-orch.ts` (shared `formatDurationMs` / `formatTokenCount` vectors)
//!
//! Assertions follow the 0.9.9 TypeScript oracle faithfully. Where current Rust
//! behavior diverges from the old oracle, tests are intentionally kept failing.

use std::collections::{BTreeMap, HashMap};

use mt_plugin_bots::delivery_queue::{BotDeliveryKind, BotQueuedDelivery};
use mt_plugin_bots::look_around::{BotLookAroundConfig, BotSuggestion, BotSuggestionStatus};
use mt_plugin_bots::mcp_tools::{BotMcpServerSummary, BotMcpTransport};
use mt_plugin_bots::observability::BotTranscriptSearchHit;
use mt_plugin_bots::skills_manage::{BotSkillScope, BotSkillSummary};
use mt_plugin_bots::transcript::BotRunTranscriptLine;
use mt_plugin_bots::types::{
    BotAccentColor, BotAgent, BotAutomation, BotAutomationKind, BotAutomationRun,
    BotAutomationRunStatus, BotAutomationTrigger, BotHandoffKind, BotHandoffRecord, BotItem,
    BotItemLink, BotItemLinkKind, BotItemPriority, BotItemStatus, BotRecord,
    BotScheduleKind, BotSessionRecord, BotSessionSource, BotSnapshot, BotStatus, BotTemplate,
    BotTemplateAutomation,
};

use crate::forms::{
    automation_template_choices, format_transcript_line, CreateBotDraft, HandoffDraft,
    LookAroundDraft, SnoozePreset,
};
use crate::model::{
    bot_initials, build_default_skill_markdown, can_snooze_item, count_needs_you, count_open_items,
    count_skills_by_scope, count_snoozed_items, describe_agent_mcp_injection, describe_run_status,
    describe_run_trigger, detect_mcp_tool_conflicts, filter_bot_items, filter_bot_skills,
    format_bytes, format_duration_ms, format_next_run, format_relative_time, format_schedule_label,
    format_snooze_until_label, format_token_count, group_search_hits, handoffs_for_bot,
    is_item_snoozed, item_priority_label, item_status_label, linked_prs_for_item,
    parse_item_snooze_until_ms, parse_mcp_json_import, parse_skill_frontmatter,
    random_mascot_avatar, redact_imported_server_for_preview, run_automation_label,
    runs_for_automation, runs_for_bot, sort_bot_automations, sort_bot_items, sort_bot_sessions,
    template_default_avatar, validate_bot_name, validate_memory_note_name, validate_schedule_input,
    validate_skill_slug, BotItemFilter, ParsedMcpImportServer, BOT_SCHEDULE_PRESETS,
};
use crate::panels::ACCENT_COLORS;
use crate::state::BotsUiState;

// ---------------------------------------------------------------------------
// Fixture builders mirroring `test-bots-model.ts`
// ---------------------------------------------------------------------------

fn make_item(
    id: &str,
    bot_id: &str,
    status: BotItemStatus,
    priority: BotItemPriority,
    created_at: u64,
    updated_at: u64,
) -> BotItem {
    BotItem {
        id: id.into(),
        bot_id: bot_id.into(),
        session_id: None,
        title: format!("Item {id}"),
        description: String::new(),
        status,
        priority,
        question: None,
        owner_answer: None,
        answer_delivery: None,
        artifacts: vec![],
        updates: vec![],
        created_at,
        updated_at,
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
    }
}

fn make_automation(
    id: &str,
    bot_id: &str,
    title: &str,
    enabled: bool,
    next_run_at: Option<u64>,
    kind: BotAutomationKind,
) -> BotAutomation {
    BotAutomation {
        id: id.into(),
        bot_id: bot_id.into(),
        title: title.into(),
        prompt: "Check status".into(),
        kind,
        enabled,
        schedule_kind: BotScheduleKind::Interval,
        schedule_expr: "30m".into(),
        last_run_at: None,
        next_run_at,
        last_status: None,
        last_summary: None,
        created_at: 1000,
        updated_at: 1000,
        extra: Default::default(),
    }
}

fn make_run(id: &str, automation_id: &str, bot_id: &str, started_at: u64) -> BotAutomationRun {
    BotAutomationRun {
        id: id.into(),
        automation_id: automation_id.into(),
        bot_id: bot_id.into(),
        trigger: BotAutomationTrigger::Schedule,
        status: BotAutomationRunStatus::Completed,
        started_at,
        finished_at: Some(started_at + 1000),
        duration_ms: 1000,
        summary: Some("ok".into()),
        error: None,
        session_id: None,
        item_id: None,
        attempts: 1,
        retried_reason: None,
        activity: vec![],
        has_transcript: false,
        kind: None,
        extra: Default::default(),
    }
}

fn make_session(id: &str, bot_id: &str, title: &str, created_at: u64, updated_at: u64) -> BotSessionRecord {
    BotSessionRecord {
        id: id.into(),
        bot_id: bot_id.into(),
        title: title.into(),
        agent: BotAgent::Pi,
        session_id: format!("chat-{id}"),
        created_at,
        updated_at,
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
    }
}

fn make_handoff(id: &str, from_bot_id: &str, to_bot_id: &str, created_at: u64) -> BotHandoffRecord {
    BotHandoffRecord {
        id: id.into(),
        from_bot_id: from_bot_id.into(),
        from_bot_name: "Alpha".into(),
        to_bot_id: to_bot_id.into(),
        to_bot_name: "Beta".into(),
        kind: BotHandoffKind::Handoff,
        title: format!("Handoff {id}"),
        message: "Please review".into(),
        priority: BotItemPriority::Normal,
        item_id: None,
        created_at,
        extra: Default::default(),
    }
}

fn make_bot(id: &str, name: &str, role: &str) -> BotRecord {
    BotRecord {
        id: id.into(),
        name: name.into(),
        folder: id.into(),
        home_path: format!("C:/tmp/{id}"),
        role: role.into(),
        avatar: "mascot:A1".into(),
        accent_color: BotAccentColor::Blue,
        status: BotStatus::Active,
        agent: BotAgent::Pi,
        provider: None,
        model: None,
        effort: None,
        permission: "acceptEdits".into(),
        sessions: vec![],
        active_session_id: None,
        main_session_id: None,
        auto_resume_on_limit: true,
        linked_projects: vec![],
        look_around: BotLookAroundConfig::default(),
        terminal_session_ids: vec![],
        imported_from: None,
        disabled_skills: vec![],
        created_at: 1000,
        updated_at: 1000,
        extra: Default::default(),
    }
}

fn empty_snapshot() -> BotSnapshot {
    BotSnapshot {
        bots: vec![],
        items: vec![],
        automations: vec![],
        runs: vec![],
        handoffs: vec![],
        templates: vec![],
        queued_deliveries: vec![],
        usage_limits: vec![],
        suggestions: vec![],
        triggers: vec![],
        groups: vec![],
        memory_history: Default::default(),
        needs_you_count: 0,
    }
}

fn sample_items() -> Vec<BotItem> {
    vec![
        make_item("i1", "bot-a", BotItemStatus::Planned, BotItemPriority::High, 100, 100),
        make_item("i2", "bot-a", BotItemStatus::NeedsYou, BotItemPriority::Normal, 200, 200),
        make_item("i3", "bot-a", BotItemStatus::Working, BotItemPriority::Urgent, 300, 300),
        make_item("i4", "bot-a", BotItemStatus::Waiting, BotItemPriority::Low, 400, 400),
        make_item("i5", "bot-a", BotItemStatus::Done, BotItemPriority::Urgent, 500, 500),
        make_item("i6", "bot-a", BotItemStatus::Canceled, BotItemPriority::High, 600, 600),
        make_item("i7", "bot-b", BotItemStatus::NeedsYou, BotItemPriority::Urgent, 700, 700),
        make_item("i8", "bot-b", BotItemStatus::Done, BotItemPriority::Low, 800, 800),
    ]
}

// ---------------------------------------------------------------------------
// Suite 2a: test-bots-avatar.ts gaps
// ---------------------------------------------------------------------------

#[test]
fn oracle_avatar_template_defaults_start_with_mascot_and_differ() {
    let bug = template_default_avatar(Some("bug-investigator"));
    let arch = template_default_avatar(Some("architecture-advisor"));
    assert!(bug.starts_with("mascot:"));
    assert!(arch.starts_with("mascot:"));
    assert_ne!(bug, arch);
}

#[test]
fn oracle_avatar_random_mascot_sweeps_pool_excluding_current_and_s2() {
    for i in 0..20 {
        let r = (i as f64) / 20.0;
        let next = random_mascot_avatar(Some("mascot:A1"), || r);
        assert_ne!(next, "mascot:A1", "draw {i} returned current mascot");
        assert_ne!(next, "mascot:S2", "draw {i} returned retired S2");
    }
    let edge = random_mascot_avatar(Some("mascot:A1"), || 0.9999);
    assert_ne!(edge, "mascot:A1");
    assert_ne!(edge, "mascot:S2");
}

// ---------------------------------------------------------------------------
// Suite 2c: test-bots-model.ts
// ---------------------------------------------------------------------------

#[test]
fn oracle_accent_colors_define_all_six_in_canonical_order() {
    let ids: Vec<BotAccentColor> = ACCENT_COLORS.iter().map(|(c, _)| *c).collect();
    assert_eq!(
        ids,
        vec![
            BotAccentColor::Blue,
            BotAccentColor::Amber,
            BotAccentColor::Green,
            BotAccentColor::Purple,
            BotAccentColor::Rose,
            BotAccentColor::Teal,
        ]
    );
    for (_, label) in ACCENT_COLORS {
        assert!(!label.is_empty());
    }
}

#[test]
fn oracle_item_status_and_priority_labels_cover_every_enum_value() {
    assert_eq!(item_status_label(BotItemStatus::Planned), "Planned");
    assert_eq!(item_status_label(BotItemStatus::Working), "In progress");
    assert_eq!(item_status_label(BotItemStatus::Waiting), "Waiting");
    assert_eq!(item_status_label(BotItemStatus::NeedsYou), "Needs you");
    assert_eq!(item_status_label(BotItemStatus::Done), "Done");
    assert_eq!(item_status_label(BotItemStatus::Canceled), "Canceled");

    assert_eq!(item_priority_label(BotItemPriority::Low), "Low");
    assert_eq!(item_priority_label(BotItemPriority::Normal), "Normal");
    assert_eq!(item_priority_label(BotItemPriority::High), "High");
    assert_eq!(item_priority_label(BotItemPriority::Urgent), "Urgent");
}

#[test]
fn oracle_schedule_presets_len_and_valid() {
    assert!(BOT_SCHEDULE_PRESETS.len() >= 4);
    for preset in &BOT_SCHEDULE_PRESETS {
        assert_eq!(validate_schedule_input(preset.kind, preset.expr), Ok(()));
        assert_eq!(format_schedule_label(preset.kind, preset.expr), preset.label);
    }
}

#[test]
fn oracle_count_needs_you_and_open_items_full_sample() {
    let items = sample_items();
    let now = 10_000;

    assert_eq!(count_needs_you(&items, None, now), 2);
    assert_eq!(count_needs_you(&items, Some("bot-a"), now), 1);
    assert_eq!(count_needs_you(&items, Some("bot-b"), now), 1);
    assert_eq!(count_needs_you(&items, Some("bot-missing"), now), 0);
    assert_eq!(count_needs_you(&[], None, now), 0);

    assert_eq!(count_open_items(&items, None, now), 5);
    assert_eq!(count_open_items(&items, Some("bot-a"), now), 4);
    assert_eq!(count_open_items(&items, Some("bot-b"), now), 1);
    assert_eq!(count_open_items(&items, Some("bot-missing"), now), 0);
}

#[test]
fn oracle_sort_bot_items_full_order_with_canceled_and_no_mutation() {
    let input = vec![
        make_item("c", "bot-a", BotItemStatus::Working, BotItemPriority::Normal, 50, 100),
        make_item("a", "bot-a", BotItemStatus::Working, BotItemPriority::Normal, 50, 100),
        make_item("b", "bot-a", BotItemStatus::Working, BotItemPriority::Normal, 10, 200),
        make_item("hi", "bot-a", BotItemStatus::Working, BotItemPriority::High, 10, 10),
        make_item("urg", "bot-a", BotItemStatus::Working, BotItemPriority::Urgent, 1, 1),
        make_item("done", "bot-a", BotItemStatus::Done, BotItemPriority::Urgent, 999, 999),
        make_item("canc", "bot-a", BotItemStatus::Canceled, BotItemPriority::Urgent, 999, 999),
        make_item("ask", "bot-a", BotItemStatus::NeedsYou, BotItemPriority::Low, 1, 1),
        make_item("wait", "bot-a", BotItemStatus::Waiting, BotItemPriority::Urgent, 500, 500),
        make_item("plan", "bot-a", BotItemStatus::Planned, BotItemPriority::Urgent, 500, 500),
    ];
    let snapshot_order: Vec<&str> = input.iter().map(|i| i.id.as_str()).collect();
    let sorted = sort_bot_items(&input);

    let after_order: Vec<&str> = input.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(after_order, snapshot_order);

    let ids: Vec<&str> = sorted.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["ask", "urg", "hi", "b", "a", "c", "wait", "plan", "done", "canc"]
    );
}

#[test]
fn oracle_filter_bot_items_all_buckets_and_unknown_bot() {
    let items = sample_items();
    let now = 10_000;

    let ids = |filter: BotItemFilter, bot_id: &str| -> Vec<String> {
        filter_bot_items(&items, bot_id, filter, now)
            .into_iter()
            .map(|i| i.id)
            .collect()
    };

    assert_eq!(ids(BotItemFilter::All, "bot-a"), vec!["i2", "i3", "i4", "i1", "i5", "i6"]);
    assert_eq!(ids(BotItemFilter::NeedsYou, "bot-a"), vec!["i2"]);
    assert_eq!(ids(BotItemFilter::Open, "bot-a"), vec!["i2", "i3", "i4", "i1"]);
    assert_eq!(ids(BotItemFilter::Done, "bot-a"), vec!["i5", "i6"]);
    assert!(ids(BotItemFilter::All, "bot-unknown").is_empty());
}

#[test]
fn oracle_sort_bot_automations_enabled_next_run_title_no_mutation() {
    let list = vec![
        make_automation("d1", "bot-a", "Alpha", false, Some(100), BotAutomationKind::Standard),
        make_automation("e-null-b", "bot-a", "Beta", true, None, BotAutomationKind::Standard),
        make_automation("e-null-a", "bot-a", "Alpha", true, None, BotAutomationKind::Standard),
        make_automation("e-late", "bot-a", "Later", true, Some(9000), BotAutomationKind::Standard),
        make_automation("e-soon", "bot-a", "Soon", true, Some(2000), BotAutomationKind::Standard),
        make_automation("d2", "bot-a", "Disabled null", false, None, BotAutomationKind::Standard),
    ];
    let before: Vec<&str> = list.iter().map(|a| a.id.as_str()).collect();
    let sorted = sort_bot_automations(&list);

    let after: Vec<&str> = list.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(after, before);

    let ids: Vec<&str> = sorted.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["e-soon", "e-late", "e-null-a", "e-null-b", "d1", "d2"]
    );
}

#[test]
fn oracle_runs_for_automation_and_runs_for_bot_sort_newest_first() {
    let runs = vec![
        make_run("r1", "a1", "bot-a", 100),
        make_run("r2", "a2", "bot-a", 300),
        make_run("r3", "a1", "bot-a", 500),
        make_run("r4", "a1", "bot-a", 500),
        make_run("r5", "a3", "bot-b", 900),
    ];

    let by_auto: Vec<String> = runs_for_automation(&runs, "a1").into_iter().map(|r| r.id).collect();
    assert_eq!(by_auto, vec!["r3", "r4", "r1"]);
    assert!(runs_for_automation(&runs, "missing").is_empty());

    let by_bot_a: Vec<String> = runs_for_bot(&runs, "bot-a").into_iter().map(|r| r.id).collect();
    assert_eq!(by_bot_a, vec!["r3", "r4", "r2", "r1"]);

    let by_bot_b: Vec<String> = runs_for_bot(&runs, "bot-b").into_iter().map(|r| r.id).collect();
    assert_eq!(by_bot_b, vec!["r5"]);
}

#[test]
fn oracle_run_automation_label_bare_fallback() {
    let titles: HashMap<String, String> = [("a1".into(), "Nightly Memory Tidy-up".into())].into();
    let triggers: HashMap<String, String> = [("trig_1".into(), "React to local file changes".into())].into();

    assert_eq!(
        run_automation_label(&make_run("r", "auto_gone", "bot-a", 0), &titles, &triggers),
        "Automation"
    );
}

#[test]
fn oracle_describe_run_status_and_trigger_all_variants() {
    assert!(describe_run_status(BotAutomationRunStatus::Quiet).contains("NO_REPLY"));
    assert!(describe_run_status(BotAutomationRunStatus::Completed).contains("Completed"));
    assert!(describe_run_status(BotAutomationRunStatus::Failed).contains("failed"));
    assert!(describe_run_status(BotAutomationRunStatus::Skipped).contains("Skipped"));
    assert!(describe_run_status(BotAutomationRunStatus::Running).contains("Running"));

    assert_eq!(describe_run_trigger(BotAutomationTrigger::Manual), "Run now");
    assert_eq!(describe_run_trigger(BotAutomationTrigger::Schedule), "Schedule");
    assert_eq!(describe_run_trigger(BotAutomationTrigger::Catchup), "Startup catch-up");
}

#[test]
fn oracle_format_schedule_label_once_without_timezone() {
    // TS oracle: `formatScheduleLabel('once', '2026-11-26T09:30:00') === 'Once: 2026-11-26 09:30'`
    assert_eq!(
        format_schedule_label(BotScheduleKind::Once, "2026-11-26T09:30:00"),
        "Once: 2026-11-26 09:30"
    );
}

#[test]
fn oracle_format_relative_time_full_past_old_date_and_future() {
    // 2026-11-26T12:00:00Z
    let now = crate::model::parse_once_timestamp("2026-11-26T12:00:00Z").unwrap();
    let old_sep = crate::model::parse_once_timestamp("2026-09-01T12:00:00Z").unwrap();

    assert_eq!(format_relative_time(None, now), "Never");
    assert_eq!(format_relative_time(Some(0), now), "Never");
    assert_eq!(format_relative_time(Some(now), now), "just now");
    assert_eq!(format_relative_time(Some(now - 9_000), now), "just now");
    assert_eq!(format_relative_time(Some(now - 45_000), now), "45s ago");
    assert_eq!(format_relative_time(Some(now - 5 * 60_000), now), "5m ago");
    assert_eq!(format_relative_time(Some(now - 3 * 3_600_000), now), "3h ago");
    assert_eq!(format_relative_time(Some(now - 7 * 86_400_000), now), "7d ago");
    assert_eq!(format_relative_time(Some(old_sep), now), "2026-09-01");

    // Future timestamps
    assert_eq!(format_relative_time(Some(now + 2_000), now), "just now");
    assert_eq!(format_relative_time(Some(now + 30_000), now), "in 30s");
    assert_eq!(format_relative_time(Some(now + 5 * 60_000), now), "in 5m");
    assert_eq!(format_relative_time(Some(now + 2 * 3_600_000), now), "in 2h");
    assert_eq!(format_relative_time(Some(now + 3 * 86_400_000), now), "in 3d");
}

#[test]
fn oracle_format_next_run_full_rounding_boundaries() {
    let now = 1_700_000_000_000u64;
    assert_eq!(format_next_run(None, now), "Not scheduled");
    assert_eq!(format_next_run(Some(now), now), "Due now");
    assert_eq!(format_next_run(Some(now - 5_000), now), "Due now");
    assert_eq!(format_next_run(Some(now + 12_300), now), "in 13s");
    assert_eq!(format_next_run(Some(now + 15 * 60_000), now), "in 15m");
    // Boundary: 59m 40s rounds to 60m -> `in 1h`, not `in 60m`
    assert_eq!(format_next_run(Some(now + 59 * 60_000 + 40_000), now), "in 1h");
    assert_eq!(format_next_run(Some(now + 2 * 3_600_000), now), "in 2h");
    assert_eq!(
        format_next_run(Some(now + 2 * 3_600_000 + 15 * 60_000), now),
        "in 2h 15m"
    );
    // Boundary: 23h 59m 40s -> `in 1d`
    assert_eq!(
        format_next_run(Some(now + 23 * 3_600_000 + 59 * 60_000 + 40_000), now),
        "in 1d"
    );
    assert_eq!(format_next_run(Some(now + 3 * 86_400_000), now), "in 3d");
}

#[test]
fn oracle_format_duration_ms_full_rounding_edges() {
    // From test-bots-model.ts
    assert_eq!(format_duration_ms(0), "0ms");
    assert_eq!(format_duration_ms(420), "420ms");
    assert_eq!(format_duration_ms(1_500), "1.5s");
    assert_eq!(format_duration_ms(9_990), "10s");
    assert_eq!(format_duration_ms(42_000), "42s");
    assert_eq!(format_duration_ms(59_600), "1m");
    assert_eq!(format_duration_ms(192_000), "3m 12s");
    assert_eq!(format_duration_ms(3_600_000), "1h");
    assert_eq!(format_duration_ms(3_900_000), "1h 5m");

    // Shared vectors from test-orch.ts
    assert_eq!(format_duration_ms(45_000), "45s");
    assert_eq!(format_duration_ms(125_000), "2m 5s");
    assert_eq!(format_duration_ms(3_720_000), "1h 2m");
}

#[test]
fn oracle_bot_initials_empty_single_multi_separators_unicode() {
    assert_eq!(bot_initials(""), "?");
    assert_eq!(bot_initials("   "), "?");
    assert_eq!(bot_initials("a"), "A");
    assert_eq!(bot_initials("Ops"), "OP");
    assert_eq!(bot_initials("Release Manager"), "RM");
    assert_eq!(bot_initials("ci-bot"), "CB");
    assert_eq!(bot_initials("qa_helper_bot"), "QH");
    assert_eq!(bot_initials("运维助手"), "运维");
    assert_eq!(bot_initials("🤖 Bot"), "🤖B");
}

#[test]
fn oracle_validate_bot_name_full_cases() {
    assert_eq!(validate_bot_name("  Release Bot  "), Ok("Release Bot".into()));
    let max60 = "a".repeat(60);
    assert_eq!(validate_bot_name(&max60), Ok(max60));
    assert!(validate_bot_name("").is_err());
    assert!(validate_bot_name("   ").is_err());
    assert!(validate_bot_name(&"a".repeat(61)).is_err());
    assert!(validate_bot_name("Bot\nEvil").is_err());
    assert!(validate_bot_name("Bot\0").is_err());
    assert!(validate_bot_name(".").is_err());
    assert!(validate_bot_name("..").is_err());
}

#[test]
fn oracle_validate_memory_note_name_full_cases() {
    assert_eq!(validate_memory_note_name("2026-11-26"), Ok("2026-11-26.md".into()));
    assert_eq!(validate_memory_note_name("2026-11-26.md"), Ok("2026-11-26.md".into()));
    assert_eq!(
        validate_memory_note_name("  release_notes-v1.2.MD  "),
        Ok("release_notes-v1.2.md".into())
    );

    let long81 = "a".repeat(81);
    for bad in [
        "",
        "   ",
        ".md",
        "../secret",
        "a/b",
        "a\\b",
        "a..b",
        "-leading-dash",
        ".hidden",
        "has spaces",
        long81.as_str(),
        "CON",
        "nul.md",
        "COM1",
        "lpt9.md",
    ] {
        assert!(
            validate_memory_note_name(bad).is_err(),
            "expected invalid memory note name: {bad:?}"
        );
    }
}

#[test]
fn oracle_handoff_kind_labels_cover_every_enum_value() {
    // TS oracle: BOT_HANDOFF_KIND_LABELS = { handoff: 'Handoff', question: 'Question', status: 'Status' }
    let mut draft = HandoffDraft::default();
    assert_eq!(draft.kind_label(), "Handoff");
    draft.cycle_kind();
    assert_eq!(draft.kind_label(), "Question");
    draft.cycle_kind();
    assert_eq!(draft.kind_label(), "Status");
}

#[test]
fn oracle_sort_bot_sessions_newest_activity_first_no_mutation() {
    let sessions = vec![
        make_session("sess-main", "bot-a", "Main", 100, 700),
        make_session("sess-thread-2", "bot-a", "Thread 2", 400, 900),
        make_session("sess-old", "bot-a", "Old", 50, 700),
    ];
    let before: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    let sorted = sort_bot_sessions(&sessions);

    let ids: Vec<&str> = sorted.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, vec!["sess-thread-2", "sess-main", "sess-old"]);

    let after: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(after, before);
    assert!(sort_bot_sessions(&[]).is_empty());
}

#[test]
fn oracle_find_tidy_up_automation_for_specific_bot() {
    let mut snap = empty_snapshot();
    snap.bots = vec![
        make_bot("bot-a", "Alpha", "Review"),
        make_bot("bot-b", "Beta", "Ops"),
        make_bot("bot-c", "Gamma", "QA"),
    ];
    snap.automations = vec![
        make_automation("a-std", "bot-a", "Auto a-std", true, Some(5000), BotAutomationKind::Standard),
        make_automation("a-none", "bot-a", "Auto a-none", true, Some(5000), BotAutomationKind::Standard),
        make_automation("a-other-tidy", "bot-b", "Auto a-other-tidy", true, Some(5000), BotAutomationKind::TidyUp),
        make_automation("a-tidy", "bot-a", "Auto a-tidy", true, Some(5000), BotAutomationKind::TidyUp),
    ];
    let mut state = BotsUiState::new(snap);
    assert_eq!(state.selected_bot_id.as_deref(), Some("bot-a"));
    assert_eq!(state.tidy_up_automation().map(|a| a.id.as_str()), Some("a-tidy"));
    assert!(state.select_bot("bot-b"));
    assert_eq!(
        state.tidy_up_automation().map(|a| a.id.as_str()),
        Some("a-other-tidy")
    );
    assert!(state.select_bot("bot-c"));
    assert_eq!(state.tidy_up_automation(), None);

    let mut only_std = empty_snapshot();
    only_std.bots = vec![make_bot("bot-a", "Alpha", "Review")];
    only_std.automations = vec![make_automation(
        "only-std",
        "bot-a",
        "Standard",
        true,
        Some(5000),
        BotAutomationKind::Standard,
    )];
    let state_std = BotsUiState::new(only_std);
    assert_eq!(state_std.tidy_up_automation(), None);
}

#[test]
fn oracle_handoffs_for_bot_filters_all_inbox_outbox_sorts_newest_no_mutation() {
    let handoffs = vec![
        make_handoff("h-out-1", "bot-a", "bot-b", 100),
        make_handoff("h-in-2", "bot-b", "bot-a", 500),
        make_handoff("h-other", "bot-b", "bot-c", 900),
        make_handoff("h-out-b", "bot-a", "bot-c", 300),
        make_handoff("h-in-a", "bot-c", "bot-a", 300),
    ];
    let before: Vec<&str> = handoffs.iter().map(|h| h.id.as_str()).collect();

    let ids = |dir: &str| -> Vec<String> {
        handoffs_for_bot(&handoffs, "bot-a", dir)
            .into_iter()
            .map(|h| h.id)
            .collect()
    };
    assert_eq!(ids("all"), vec!["h-in-2", "h-in-a", "h-out-b", "h-out-1"]);
    assert_eq!(ids("inbox"), vec!["h-in-2", "h-in-a"]);
    assert_eq!(ids("outbox"), vec!["h-out-b", "h-out-1"]);
    assert!(handoffs_for_bot(&handoffs, "bot-missing", "all").is_empty());

    let after: Vec<&str> = handoffs.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(after, before);
}

#[test]
fn oracle_automation_templates_for_bot_recommends_by_role_deduplicates_and_includes_tidy_up() {
    let templates = vec![
        BotTemplate {
            id: "code-reviewer".into(),
            name: "Code Reviewer".into(),
            role: "Review".into(),
            avatar: "CR".into(),
            accent_color: BotAccentColor::Blue,
            category: "Coding".into(),
            description: "Reviews diffs".into(),
            soul_markdown: String::new(),
            memory_markdown: String::new(),
            suggested_automations: vec![
                BotTemplateAutomation {
                    title: "Recent Commits Review".into(),
                    prompt: "Check recent commits.".into(),
                    schedule_kind: BotScheduleKind::Cron,
                    schedule_expr: "0 9 * * 1-5".into(),
                    default_enabled: false,
                },
                BotTemplateAutomation {
                    title: "Shared Check".into(),
                    prompt: "Review copy.".into(),
                    schedule_kind: BotScheduleKind::Interval,
                    schedule_expr: "4h".into(),
                    default_enabled: false,
                },
            ],
            starter_skills: vec![],
        },
        BotTemplate {
            id: "release-ops".into(),
            name: "Release & Ops".into(),
            role: "Ops".into(),
            avatar: "RO".into(),
            accent_color: BotAccentColor::Amber,
            category: "Ops & Delivery".into(),
            description: "Release guard".into(),
            soul_markdown: String::new(),
            memory_markdown: String::new(),
            suggested_automations: vec![
                BotTemplateAutomation {
                    title: "Shared Check".into(),
                    prompt: "Duplicate title should be deduplicated.".into(),
                    schedule_kind: BotScheduleKind::Interval,
                    schedule_expr: "2h".into(),
                    default_enabled: false,
                },
                BotTemplateAutomation {
                    title: "Release Readiness Digest".into(),
                    prompt: "Check changelog and tags.".into(),
                    schedule_kind: BotScheduleKind::Cron,
                    schedule_expr: "0 10 * * 5".into(),
                    default_enabled: false,
                },
            ],
            starter_skills: vec![],
        },
    ];
    let bot = make_bot("bot-a", "My Reviewer", "Review");
    let choices = automation_template_choices(&templates, Some(&bot));
    let summary: Vec<(&str, &str, bool)> = choices
        .iter()
        .map(|c| (c.title.as_str(), c.template_name.as_str(), c.recommended))
        .collect();
    // TS oracle: matching role template recommended first, built-in Nightly Memory Tidy-up
    // included as recommended, duplicate "Shared Check" deduplicated, remaining non-recommended.
    assert_eq!(
        summary,
        vec![
            ("Recent Commits Review", "Code Reviewer", true),
            ("Shared Check", "Code Reviewer", true),
            ("Nightly Memory Tidy-up", "Built-in", true),
            ("Release Readiness Digest", "Release & Ops", false),
        ]
    );
}

#[test]
fn oracle_group_items_merges_done_and_canceled_into_closed_and_groups_snoozed() {
    let base_now = crate::model::parse_once_timestamp("2026-05-01T14:30:00Z").unwrap();
    let iso_1h = crate::forms::iso_from_epoch_ms(base_now + 3_600_000);
    let iso_expired = crate::forms::iso_from_epoch_ms(base_now - 10_000);

    let mut active_snooze = make_item(
        "snz-active",
        "bot-a",
        BotItemStatus::NeedsYou,
        BotItemPriority::High,
        base_now,
        base_now,
    );
    active_snooze.snoozed_until = Some(iso_1h.clone());

    let mut expired_snooze = make_item(
        "snz-expired",
        "bot-a",
        BotItemStatus::NeedsYou,
        BotItemPriority::Normal,
        base_now,
        base_now,
    );
    expired_snooze.snoozed_until = Some(iso_expired);

    let mut done_item = make_item(
        "snz-done",
        "bot-a",
        BotItemStatus::Done,
        BotItemPriority::Normal,
        base_now,
        base_now,
    );
    done_item.snoozed_until = Some(iso_1h);

    let canceled_item = make_item(
        "canc-1",
        "bot-a",
        BotItemStatus::Canceled,
        BotItemPriority::Normal,
        base_now,
        base_now - 200,
    );

    let mut snap = empty_snapshot();
    snap.bots = vec![make_bot("bot-a", "Alpha", "Review")];
    snap.items = vec![active_snooze, expired_snooze, done_item, canceled_item];
    let state = BotsUiState::new(snap);

    let groups = state.grouped_items("bot-a", BotItemFilter::All, base_now);
    let summary: Vec<(String, Vec<String>)> = groups
        .into_iter()
        .map(|(k, list, _)| (k, list.into_iter().map(|i| i.id).collect()))
        .collect();

    // TS oracle: expired snooze surfaces in needs_you, active snooze in snoozed,
    // and done + canceled merge into closed.
    assert_eq!(
        summary,
        vec![
            ("needs_you".into(), vec!["snz-expired".into()]),
            ("snoozed".into(), vec!["snz-active".into()]),
            ("closed".into(), vec!["snz-done".into(), "canc-1".into()]),
        ]
    );
}

#[test]
fn oracle_linked_prs_for_item_extracts_only_pr_links() {
    let mut item = make_item(
        "item-1",
        "bot-a",
        BotItemStatus::Working,
        BotItemPriority::Normal,
        100,
        100,
    );
    item.links = vec![
        BotItemLink {
            kind: BotItemLinkKind::Worker,
            r#ref: "w-1".into(),
            label: Some("Fix build".into()),
            url: None,
            linked_at: 100,
        },
        BotItemLink {
            kind: BotItemLinkKind::PullRequest,
            r#ref: "https://github.com/org/repo/pull/42".into(),
            label: None,
            url: None,
            linked_at: 200,
        },
        BotItemLink {
            kind: BotItemLinkKind::PullRequest,
            r#ref: "77".into(),
            label: None,
            url: None,
            linked_at: 300,
        },
    ];
    assert_eq!(
        linked_prs_for_item(&item),
        vec![
            "https://github.com/org/repo/pull/42".to_string(),
            "77".to_string(),
        ]
    );
}

#[test]
fn oracle_held_and_queued_deliveries_for_bot_and_session() {
    let mut snap = empty_snapshot();
    snap.bots = vec![
        make_bot("bot-a", "Alpha", "Review"),
        make_bot("bot-b", "Beta", "Ops"),
    ];
    snap.queued_deliveries = vec![
        BotQueuedDelivery {
            id: "d1".into(),
            bot_id: "bot-a".into(),
            session_id: "s1".into(),
            kind: BotDeliveryKind::ItemAnswer,
            item_id: None,
            request_id: None,
            prompt: "yes".into(),
            attachments: vec![],
            held_by_owner: true,
            created_at: 10,
        },
        BotQueuedDelivery {
            id: "d2".into(),
            bot_id: "bot-a".into(),
            session_id: "s1".into(),
            kind: BotDeliveryKind::ItemAnswer,
            item_id: None,
            request_id: None,
            prompt: "go".into(),
            attachments: vec![],
            held_by_owner: false,
            created_at: 20,
        },
        BotQueuedDelivery {
            id: "d3".into(),
            bot_id: "bot-b".into(),
            session_id: "s2".into(),
            kind: BotDeliveryKind::ItemAnswer,
            item_id: None,
            request_id: None,
            prompt: "no".into(),
            attachments: vec![],
            held_by_owner: true,
            created_at: 30,
        },
    ];
    let state = BotsUiState::new(snap);

    let held: Vec<&str> = state
        .held_deliveries_for_bot("bot-a")
        .into_iter()
        .map(|d| d.id.as_str())
        .collect();
    assert_eq!(held, vec!["d1"]);

    // TS oracle: queuedDeliveriesForSession excludes heldByOwner=true deliveries.
    let queued: Vec<&str> = state
        .queued_deliveries_for_session("s1")
        .into_iter()
        .map(|d| d.id.as_str())
        .collect();
    assert_eq!(queued, vec!["d2"]);
}

#[test]
fn oracle_initial_suggested_automations_only_preselects_default_enabled_true() {
    let tpl_daily = BotTemplate {
        id: "t-daily".into(),
        name: "Morning Brief".into(),
        role: "Briefing".into(),
        avatar: "MB".into(),
        accent_color: BotAccentColor::Blue,
        category: "Daily & Personal".into(),
        description: "Daily brief".into(),
        soul_markdown: String::new(),
        memory_markdown: String::new(),
        suggested_automations: vec![BotTemplateAutomation {
            title: "Morning Digest".into(),
            prompt: "Summarize".into(),
            schedule_kind: BotScheduleKind::Cron,
            schedule_expr: "0 9 * * *".into(),
            default_enabled: false,
        }],
        starter_skills: vec![],
    };
    let tpl_code = BotTemplate {
        id: "t-code".into(),
        name: "Code Reviewer".into(),
        role: "Review".into(),
        avatar: "CR".into(),
        accent_color: BotAccentColor::Green,
        category: "Coding".into(),
        description: "Reviews diffs".into(),
        soul_markdown: String::new(),
        memory_markdown: String::new(),
        suggested_automations: vec![
            BotTemplateAutomation {
                title: "PR Check".into(),
                prompt: "Check PRs".into(),
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "1h".into(),
                default_enabled: false,
            },
            BotTemplateAutomation {
                title: "Opt-in Check".into(),
                prompt: "Opt-in".into(),
                schedule_kind: BotScheduleKind::Interval,
                schedule_expr: "2h".into(),
                default_enabled: true,
            },
        ],
        starter_skills: vec![],
    };

    let mut d0 = CreateBotDraft::default();
    d0.apply_template(&tpl_daily);
    assert!(d0.selected_suggested_indices.is_empty());

    let mut d1 = CreateBotDraft::default();
    d1.apply_template(&tpl_code);
    assert_eq!(d1.selected_suggested_indices, vec![1]);

    let d_none = CreateBotDraft::default();
    assert!(d_none.selected_suggested_indices.is_empty());
}

#[test]
fn oracle_open_suggestions_filters_open_isolates_bot_orders_by_priority_then_newest() {
    let make_s = |id: &str,
                  bot_id: &str,
                  title: &str,
                  priority: BotItemPriority,
                  status: BotSuggestionStatus,
                  created_at: u64| BotSuggestion {
        id: id.into(),
        bot_id: bot_id.into(),
        title: title.into(),
        rationale: "rationale".into(),
        fingerprint: format!("fp-{id}"),
        priority,
        status,
        project_path: None,
        created_at,
        updated_at: created_at,
        resolved_at: None,
        started_item_id: None,
        extra: Default::default(),
    };

    let mut snap = empty_snapshot();
    snap.bots = vec![
        make_bot("bot-a", "Alpha", "Review"),
        make_bot("bot-b", "Beta", "Ops"),
    ];
    snap.suggestions = vec![
        make_s("s-low", "bot-a", "Clean TODOs", BotItemPriority::Low, BotSuggestionStatus::Open, 500),
        make_s("s-high-old", "bot-a", "Review PR #12", BotItemPriority::High, BotSuggestionStatus::Open, 100),
        make_s("s-high-new", "bot-a", "Fix flaky test", BotItemPriority::High, BotSuggestionStatus::Open, 300),
        make_s("s-dismissed", "bot-a", "Dismissed idea", BotItemPriority::Urgent, BotSuggestionStatus::Dismissed, 900),
        make_s("s-other-bot", "bot-b", "Other bot work", BotItemPriority::Urgent, BotSuggestionStatus::Open, 999),
    ];
    let state = BotsUiState::new(snap);

    // TS oracle: priority desc (urgent > high > normal > low), then newest createdAt desc.
    let ids: Vec<String> = state
        .open_suggestions("bot-a")
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(ids, vec!["s-high-new", "s-high-old", "s-low"]);
}

#[test]
fn oracle_look_around_interval_options_cycle_2_4_8_24() {
    let mut draft = LookAroundDraft {
        every_hours: 2,
        ..Default::default()
    };
    let mut seen = vec![draft.every_hours];
    for _ in 0..3 {
        draft.cycle_hours();
        seen.push(draft.every_hours);
    }
    assert_eq!(seen, vec![2, 4, 8, 24]);
}

#[test]
fn oracle_transcript_line_formatting_all_variants() {
    let samples = [
        BotRunTranscriptLine::Prompt {
            ts: 1,
            text: "Check CI".into(),
        },
        BotRunTranscriptLine::ToolCall {
            ts: 2,
            tool: "bash".into(),
            input: Some("git status".into()),
        },
        BotRunTranscriptLine::PolicyDenied {
            ts: 3,
            tool: "bots_delete".into(),
            reason: "not allowed in automation".into(),
        },
        BotRunTranscriptLine::Usage {
            ts: 4,
            input_tokens: 1200,
            output_tokens: 340,
            cache_tokens: 0,
            cost_usd: Some(0.0123),
        },
        BotRunTranscriptLine::Truncated {
            ts: 5,
            max_bytes: Some(524_288),
            reason: Some("size cap".into()),
        },
    ];
    assert!(format_transcript_line(&samples[0]).contains("Check CI"));
    let tc = format_transcript_line(&samples[1]);
    assert!(tc.contains("bash") && tc.contains("git status"));
    let pd = format_transcript_line(&samples[2]);
    assert!(pd.contains("bots_delete") && pd.contains("not allowed in automation"));
    let usage = format_transcript_line(&samples[3]);
    assert!(usage.contains("1200") && usage.contains("340") && usage.contains("$0.0123"));
    assert!(format_transcript_line(&samples[4]).contains("truncated"));
}

#[test]
fn oracle_detect_mcp_tool_conflicts_bots_model_fixture() {
    let mk = |name: &str, transport: BotMcpTransport, enabled: bool, url: Option<&str>, cmd: Option<&str>, args: &[&str]| {
        BotMcpServerSummary {
            name: name.into(),
            transport,
            enabled,
            url: url.map(str::to_string),
            command: cmd.map(str::to_string),
            args: args.iter().map(|s| s.to_string()).collect(),
            credential_id: None,
            env_credential_id: None,
            header_names: vec![],
            env_names: vec![],
            has_credentials: false,
        }
    };
    let servers = vec![
        mk("linear-a", BotMcpTransport::Http, true, Some("https://mcp.linear.app/mcp"), None, &[]),
        mk("linear-b", BotMcpTransport::Http, true, Some("https://mcp.linear.app/mcp"), None, &[]),
        mk("linear-disabled", BotMcpTransport::Http, false, Some("https://mcp.linear.app/mcp"), None, &[]),
        mk("local-fs", BotMcpTransport::Stdio, true, None, Some("npx"), &["-y", "fs-mcp"]),
    ];
    let conflicts = detect_mcp_tool_conflicts(&servers);
    assert!(conflicts.contains_key("linear-a"));
    assert!(conflicts.contains_key("linear-b"));
    assert!(!conflicts.contains_key("linear-disabled"));
    assert!(!conflicts.contains_key("local-fs"));
}

#[test]
fn oracle_snooze_helpers_full_lifecycle() {
    let base_now = crate::model::parse_once_timestamp("2026-05-01T14:30:00Z").unwrap();
    let iso_1h = crate::forms::iso_from_epoch_ms(base_now + SnoozePreset::OneHour.offset_ms().unwrap());
    let iso_expired = crate::forms::iso_from_epoch_ms(base_now - 10_000);

    let mut active_snooze = make_item(
        "snz-active",
        "bot-a",
        BotItemStatus::NeedsYou,
        BotItemPriority::High,
        base_now,
        base_now,
    );
    active_snooze.snoozed_until = Some(iso_1h.clone());

    let mut expired_snooze = make_item(
        "snz-expired",
        "bot-a",
        BotItemStatus::NeedsYou,
        BotItemPriority::Normal,
        base_now,
        base_now,
    );
    expired_snooze.snoozed_until = Some(iso_expired.clone());

    let mut done_with_snooze = make_item(
        "snz-done",
        "bot-a",
        BotItemStatus::Done,
        BotItemPriority::Normal,
        base_now,
        base_now,
    );
    done_with_snooze.snoozed_until = Some(iso_1h.clone());

    assert_eq!(parse_item_snooze_until_ms(&active_snooze), Some(base_now + 3_600_000));
    assert!(is_item_snoozed(&active_snooze, base_now));
    assert!(!is_item_snoozed(&expired_snooze, base_now));
    assert!(!is_item_snoozed(&done_with_snooze, base_now));
    assert!(can_snooze_item(&active_snooze));
    assert!(!can_snooze_item(&done_with_snooze));
    assert!(
        format_snooze_until_label(Some(&iso_1h), base_now)
            .is_some_and(|s| s.starts_with("Snoozed until "))
    );
    assert_eq!(format_snooze_until_label(Some(&iso_expired), base_now), None);

    let set = vec![active_snooze, expired_snooze, done_with_snooze];
    assert_eq!(count_needs_you(&set, Some("bot-a"), base_now), 1);
    assert_eq!(count_open_items(&set, Some("bot-a"), base_now), 1);
    assert_eq!(count_snoozed_items(&set, Some("bot-a"), base_now), 1);

    let snoozed_ids: Vec<String> = filter_bot_items(&set, "bot-a", BotItemFilter::Snoozed, base_now)
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(snoozed_ids, vec!["snz-active"]);

    let needs_ids: Vec<String> = filter_bot_items(&set, "bot-a", BotItemFilter::NeedsYou, base_now)
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(needs_ids, vec!["snz-expired"]);
}

// ---------------------------------------------------------------------------
// Suite 3a: test-bots-observability-model.ts gaps + test-orch.ts formatTokenCount
// ---------------------------------------------------------------------------

#[test]
fn oracle_observability_format_bytes_1_25_gb_and_group_hits_count() {
    assert_eq!(format_bytes(1_342_177_280), "1.25 GB");
    // From test-orch.ts
    assert_eq!(format_token_count(12_400), "12K");

    let hits = vec![
        BotTranscriptSearchHit {
            source: "group".into(),
            bot_id: Some("bot_a".into()),
            bot_name: Some("Reviewer".into()),
            group_id: Some("grp_1".into()),
            group_name: Some("Release Squad".into()),
            run_id: None,
            automation_id: None,
            role: "assistant".into(),
            timestamp: 300,
            line_index: 2,
            snippet: "Deployment pipeline green".into(),
        },
        BotTranscriptSearchHit {
            source: "run".into(),
            bot_id: Some("bot_a".into()),
            bot_name: Some("Reviewer".into()),
            group_id: None,
            group_name: None,
            run_id: Some("run_1".into()),
            automation_id: Some("auto_1".into()),
            role: "user".into(),
            timestamp: 200,
            line_index: 0,
            snippet: "Check DEPLOYMENT status".into(),
        },
    ];
    let grouped = group_search_hits(&hits);
    assert_eq!(grouped.len(), 2);
    assert_eq!(grouped[0].hits.len(), 1);
    assert_eq!(grouped[1].hits.len(), 1);
}

// ---------------------------------------------------------------------------
// Suite 3b: test-bots-skills-mcp-model.ts gaps
// ---------------------------------------------------------------------------

#[test]
fn oracle_validate_skill_slug_remaining_edge_cases() {
    let max64 = "a".repeat(64);
    assert_eq!(validate_skill_slug(&max64), Ok(max64));
    assert!(validate_skill_slug("   ").is_err());
    assert!(validate_skill_slug("_leading_underscore").is_err());
    assert!(validate_skill_slug("has.dot").is_err());
}

#[test]
fn oracle_parse_skill_frontmatter_and_default_markdown_remaining_assertions() {
    let folded = "---\nname: release-audit\ndescription: >-\n  Verify changelog entries,\n  version numbers, and tag state.\n---\nBody line 1\nBody line 2";
    let parsed_folded = parse_skill_frontmatter(folded);
    assert_eq!(parsed_folded.name.as_deref(), Some("release-audit"));

    let no_fm_crlf = [
        "```bash",
        "# Not a heading inside fence",
        "```",
        "",
        "## Subheading first",
        "# Actual Skill Title",
        "",
        "Details here.",
    ]
    .join("\r\n");
    let res = parse_skill_frontmatter(&no_fm_crlf);
    assert_eq!(res.name.as_deref(), Some("Actual Skill Title"));
    assert_eq!(res.description, None);
    assert!(res.body.contains("## Subheading first"));

    let plain = "Just plain instructions without headings.";
    let plain_res = parse_skill_frontmatter(plain);
    assert_eq!(plain_res.name, None);
    assert_eq!(plain_res.description, None);
    assert_eq!(plain_res.body, plain);

    let unclosed = "---\nname: broken\n# Fallback Heading\nBody";
    let unclosed_res = parse_skill_frontmatter(unclosed);
    assert_eq!(unclosed_res.name.as_deref(), Some("Fallback Heading"));
    assert_eq!(unclosed_res.description, None);
    assert_eq!(unclosed_res.body, unclosed);

    let md = build_default_skill_markdown(
        "pr-review-helper",
        Some("PR Review Helper"),
        Some("Review diffs for edge cases: bugs & regressions."),
    );
    let reparsed = parse_skill_frontmatter(&md);
    assert!(reparsed.body.starts_with("# PR Review Helper"));
}

#[test]
fn oracle_filter_bot_skills_matches_project_name_source_label_and_description() {
    let mk = |key: &str,
              slug: &str,
              name: &str,
              description: &str,
              scope: BotSkillScope,
              enabled: bool,
              project_name: Option<&str>,
              source_label: Option<&str>| BotSkillSummary {
        key: key.into(),
        slug: slug.into(),
        name: name.into(),
        description: description.into(),
        scope,
        enabled,
        editable: true,
        toggleable: true,
        mounted: false,
        mount_mode: None,
        mount_name: None,
        project_name: project_name.map(str::to_string),
        project_path: None,
        source_label: source_label.map(str::to_string),
        source_path: "/tmp".into(),
        file_count: 1,
        updated_at: None,
    };

    let fixture = vec![
        mk("g-1", "global-z", "Zebra Global", "Global helper", BotSkillScope::Global, true, None, Some("~/.pi/skills")),
        mk("p-1", "proj-disabled", "Alpha Project", "Repo deploy workflow", BotSkillScope::Project, false, Some("MultiTerminals"), Some(".agents/skills")),
        mk("b-1", "bot-disabled", "Alpha Bot", "Local bot skill", BotSkillScope::Bot, false, None, None),
        mk("b-2", "bot-enabled", "Zeta Bot", "Local enabled skill", BotSkillScope::Bot, true, None, None),
        mk("p-2", "proj-enabled", "Beta Project", "PR review checklist", BotSkillScope::Project, true, Some("CoreApp"), None),
    ];
    let snapshot = fixture.clone();

    let counts = count_skills_by_scope(&fixture);
    assert_eq!(counts.all, 5);
    assert_eq!(counts.bot, 2);
    assert_eq!(counts.project, 2);
    assert_eq!(counts.global, 1);
    assert_eq!(counts.enabled, 3);
    assert_eq!(counts.disabled, 2);

    let keys = |scope: Option<BotSkillScope>, q: &str| -> Vec<String> {
        filter_bot_skills(&fixture, scope, q)
            .into_iter()
            .map(|s| s.key)
            .collect()
    };

    assert_eq!(keys(None, ""), vec!["b-2", "b-1", "p-2", "p-1", "g-1"]);
    assert_eq!(keys(Some(BotSkillScope::Project), "multiterminals"), vec!["p-1"]);
    assert_eq!(keys(None, "~/.pi/"), vec!["g-1"]);
    assert_eq!(keys(Some(BotSkillScope::Bot), "LOCAL"), vec!["b-2", "b-1"]);
    assert_eq!(fixture, snapshot);
}

#[test]
fn oracle_parse_mcp_json_import_full_field_and_warning_assertions() {
    let claude = r#"{
        "mcpServers": {
            "github": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": { "GITHUB_PERSONAL_ACCESS_TOKEN": "ghp_super_secret" }
            },
            "linear": {
                "url": "https://mcp.linear.app/mcp",
                "headers": { "Authorization": "Bearer lin_secret_token" }
            }
        }
    }"#;
    let r1 = parse_mcp_json_import(claude);
    assert!(r1.ok);
    assert!(r1.warnings.is_empty());
    assert_eq!(r1.servers.len(), 2);
    assert_eq!(r1.servers[0].name, "github");
    assert!(r1.servers[0].enabled);
    assert_eq!(r1.servers[1].name, "linear");
    assert!(r1.servers[1].enabled);
    assert_eq!(
        r1.servers[1].headers.get("Authorization").map(String::as_str),
        Some("Bearer lin_secret_token")
    );

    let r2b = parse_mcp_json_import(
        r#"[{"name":"fetch","command":"uvx","args":["mcp-server-fetch"]},{"name":"docs","httpUrl":"https://docs.example.com/mcp"}]"#,
    );
    assert!(r2b.ok);
    let pairs: Vec<String> = r2b
        .servers
        .iter()
        .map(|s| format!("{}:{:?}", s.name, s.transport))
        .collect();
    assert_eq!(pairs, vec!["fetch:Stdio", "docs:Http"]);

    let single_default = parse_mcp_json_import(r#"{"url":"https://example.com/mcp"}"#);
    assert!(single_default.ok);
    assert_eq!(single_default.servers[0].name, "imported-mcp");
    assert_eq!(single_default.servers[0].transport, BotMcpTransport::Http);

    let single_named =
        parse_mcp_json_import(r#"{"name":"local-fs","command":"npx","args":["-y","server"]}"#);
    assert!(single_named.ok);
    assert_eq!(single_named.servers[0].name, "local-fs");
    assert_eq!(single_named.servers[0].transport, BotMcpTransport::Stdio);

    let empty = parse_mcp_json_import("   ");
    assert!(!empty.ok);
    assert!(empty.error.is_some());

    let empty_obj = parse_mcp_json_import("{}");
    assert!(!empty_obj.ok);
    assert!(empty_obj.servers.is_empty());

    let empty_mcp = parse_mcp_json_import(r#"{"mcpServers":{}}"#);
    assert!(!empty_mcp.ok);
    assert!(empty_mcp.servers.is_empty());

    let mixed = parse_mcp_json_import(
        r#"{
            "mcpServers": {
                "bad.dotted.name": { "url": "https://example.com/mcp" },
                "evil_scheme": { "url": "javascript:alert(1)" },
                "file_scheme": { "url": "file:///etc/passwd" },
                "bad_cmd": { "command": "npx\nrm -rf" },
                "bad_env": {
                    "command": "npx",
                    "args": ["-y", "ok"],
                    "env": { "BAD=KEY": "1", "GOOD_KEY": "secret-val" }
                },
                "BAD_ENV": { "command": "uvx", "args": ["duplicate-case"] }
            }
        }"#,
    );
    assert!(mixed.ok);
    assert_eq!(mixed.servers.len(), 1);
    assert_eq!(mixed.servers[0].name, "bad_env");
    assert_eq!(
        mixed.servers[0].env,
        BTreeMap::from([("GOOD_KEY".to_string(), "secret-val".to_string())])
    );
    assert!(mixed.warnings.len() >= 6);
}

#[test]
fn oracle_redact_imported_server_no_secrets_and_stdio_count() {
    let stdio = ParsedMcpImportServer {
        name: "github".into(),
        transport: BotMcpTransport::Stdio,
        enabled: true,
        url: None,
        headers: BTreeMap::new(),
        command: Some("npx".into()),
        args: vec!["-y".into(), "@modelcontextprotocol/server-github".into()],
        env: BTreeMap::from([(
            "GITHUB_PERSONAL_ACCESS_TOKEN".into(),
            "ghp_1234567890_secret".into(),
        )]),
    };
    let stdio_preview = redact_imported_server_for_preview(&stdio);
    assert_eq!(stdio_preview.secret_key_count, 1);

    let no_secrets = redact_imported_server_for_preview(&ParsedMcpImportServer {
        name: "playwright".into(),
        transport: BotMcpTransport::Stdio,
        enabled: true,
        url: None,
        headers: BTreeMap::new(),
        command: Some("npx".into()),
        args: vec!["-y".into(), "@playwright/mcp@latest".into()],
        env: BTreeMap::new(),
    });
    assert!(!no_secrets.has_secrets);
    assert_eq!(no_secrets.secret_key_count, 0);
}

#[test]
fn oracle_describe_agent_mcp_injection_support_flags() {
    for agent in ["pi", "claude", "codex"] {
        let info = describe_agent_mcp_injection(agent);
        assert!(info.supports_stdio, "{agent} should support stdio");
        assert!(info.supports_http, "{agent} should support http");
    }
    let other = describe_agent_mcp_injection("custom-agent");
    assert!(!other.headline.is_empty());
    assert!(!other.detail.is_empty());
}
