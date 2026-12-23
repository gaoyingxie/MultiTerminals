//! Automation form validation tests: pristine forms stay quiet, while edited
//! or submitted schedules surface validation without bypassing create checks.

use mt_plugin_bots::types::{BotAutomation, BotAutomationKind, BotScheduleKind};

use crate::actions::BotsAction;
use crate::forms::AutomationDraft;
use crate::headless::fixture_service;
use crate::model::SchedulePreview;
use crate::state::BotsUiState;

const NOW: u64 = 1_700_000_000_000;

fn loaded() -> BotsUiState {
    let backend = fixture_service();
    let snapshot = backend.snapshot();
    let mut state = BotsUiState::new(snapshot);
    state.run_sync(&backend, BotsAction::Refresh, NOW);
    state
}

#[test]
fn automation_pristine_form_stays_quiet_until_touched_or_submitted() {
    let state = loaded();
    let mut d = AutomationDraft::new_for_bot(state.selected_bot());
    assert!(!d.schedule_touched);
    assert_eq!(d.schedule_error(), None);
    assert_eq!(d.schedule_preview(NOW), SchedulePreview::Idle);

    // Pristine empty schedule still cannot be submitted.
    d.title = "Nightly".into();
    d.prompt = "Check".into();
    assert!(d.to_action("bot_alpha").is_err());
    assert_eq!(d.schedule_error(), None);

    // Editing/checking/submitting marks the schedule touched and surfaces the error.
    d.mark_schedule_touched();
    assert_eq!(
        d.schedule_error().as_deref(),
        Some("Schedule expression is required.")
    );
    match d.schedule_preview(NOW) {
        SchedulePreview::Invalid(err) => {
            assert!(err.contains("Schedule expression is required."), "{err}")
        }
        other => panic!("expected invalid preview, got {other:?}"),
    }

    // A valid schedule passes and previews normally.
    d.expr = "30m".into();
    assert_eq!(d.schedule_error(), None);
    match d.schedule_preview(NOW) {
        SchedulePreview::Valid(text) => assert!(text.contains("Next run")),
        other => panic!("expected valid preview, got {other:?}"),
    }
    assert!(d.to_action("bot_alpha").is_ok());

    // Edited invalid input surfaces validation once touched.
    d.expr = "2s".into();
    assert!(d.schedule_error().is_some());
    assert!(matches!(d.schedule_preview(NOW), SchedulePreview::Invalid(_)));
    assert!(d.to_action("bot_alpha").is_err());
}

#[test]
fn automation_form_touch_state_resets_on_new_and_valid_edit_stays_clean() {
    let mut state = loaded();
    assert_eq!(state.automation_draft.schedule_error(), None);
    assert_eq!(
        state.automation_draft.schedule_preview(NOW),
        SchedulePreview::Idle
    );
    state.automation_draft.mark_schedule_touched();
    assert!(state.automation_draft.schedule_error().is_some());
    state.start_new_automation();
    assert!(!state.automation_draft.schedule_touched);
    assert_eq!(state.automation_draft.schedule_error(), None);

    let existing = BotAutomation {
        id: "auto_alpha".into(),
        bot_id: "bot_alpha".into(),
        title: "Existing".into(),
        prompt: "Run".into(),
        kind: BotAutomationKind::Standard,
        enabled: true,
        schedule_kind: BotScheduleKind::Cron,
        schedule_expr: "0 9 * * *".into(),
        last_run_at: None,
        next_run_at: None,
        last_status: None,
        last_summary: None,
        created_at: 1,
        updated_at: 1,
        extra: Default::default(),
    };
    let mut edit = AutomationDraft::from_automation(&existing, state.selected_bot());
    assert_eq!(edit.schedule_error(), None);
    assert!(matches!(edit.schedule_preview(NOW), SchedulePreview::Valid(_)));
    edit.expr = "bad".into();
    edit.mark_schedule_touched();
    assert!(edit.schedule_error().is_some());
}
