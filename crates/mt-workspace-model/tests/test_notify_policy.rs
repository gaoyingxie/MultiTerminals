//! Port of `tests/test-notify-policy.ts` plus boundary checks.

use mt_workspace_model::notify_policy::*;

fn decision() -> NotifyDecision {
    NotifyDecision {
        settings: NotificationSettings::default(),
        kind: NotifyKind::Done,
        on_screen: false,
        last_at: None,
        last_kind: None,
        now: 1_000_000.0,
    }
}

// ------------------------------------------------------------------ switches

#[test]
fn the_shipped_defaults_let_both_kinds_through() {
    assert_eq!(admit_notice(&decision()), None);
    assert_eq!(
        admit_notice(&NotifyDecision {
            kind: NotifyKind::NeedsInput,
            ..decision()
        }),
        None
    );
}

#[test]
fn enabled_false_closes_both_kinds() {
    let settings = NotificationSettings {
        enabled: false,
        ..NotificationSettings::default()
    };
    assert_eq!(
        admit_notice(&NotifyDecision {
            settings,
            ..decision()
        }),
        Some(NotifyDrop::Off)
    );
    assert_eq!(
        admit_notice(&NotifyDecision {
            settings,
            kind: NotifyKind::NeedsInput,
            ..decision()
        }),
        Some(NotifyDrop::Off)
    );
}

#[test]
fn the_master_switch_outranks_the_per_kind_switches() {
    let settings = NotificationSettings {
        enabled: false,
        task_complete: false,
        needs_input: false,
    };
    assert_eq!(
        admit_notice(&NotifyDecision {
            settings,
            ..decision()
        }),
        Some(NotifyDrop::Off)
    );
}

#[test]
fn task_complete_false_silences_a_finished_turn_but_not_a_blocked_one() {
    let settings = NotificationSettings {
        task_complete: false,
        ..NotificationSettings::default()
    };
    assert_eq!(
        admit_notice(&NotifyDecision {
            settings,
            ..decision()
        }),
        Some(NotifyDrop::KindOff)
    );
    assert_eq!(
        admit_notice(&NotifyDecision {
            settings,
            kind: NotifyKind::NeedsInput,
            ..decision()
        }),
        None
    );
}

#[test]
fn needs_input_false_silences_the_blocked_agent_but_not_the_finished_turn() {
    let settings = NotificationSettings {
        needs_input: false,
        ..NotificationSettings::default()
    };
    assert_eq!(
        admit_notice(&NotifyDecision {
            settings,
            kind: NotifyKind::NeedsInput,
            ..decision()
        }),
        Some(NotifyDrop::KindOff)
    );
    assert_eq!(
        admit_notice(&NotifyDecision {
            settings,
            ..decision()
        }),
        None
    );
}

// ------------------------------------------------------------------ attention

#[test]
fn the_tab_you_are_looking_at_does_not_get_a_notification() {
    assert_eq!(
        admit_notice(&NotifyDecision {
            on_screen: true,
            ..decision()
        }),
        Some(NotifyDrop::OnScreen)
    );
}

#[test]
fn a_cooldown_does_not_hide_the_fact_that_you_are_looking_at_it() {
    let now = 1_000_000.0;
    assert_eq!(
        admit_notice(&NotifyDecision {
            on_screen: true,
            last_at: Some(now - 10.0),
            now,
            ..decision()
        }),
        Some(NotifyDrop::OnScreen)
    );
}

// ------------------------------------------------------------------ cooldown

#[test]
fn a_repeat_inside_the_window_is_dropped() {
    let now = 1_000_000.0;
    assert_eq!(
        admit_notice(&NotifyDecision {
            last_at: Some(now - (NOTIFY_COOLDOWN_MS - 1.0)),
            now,
            ..decision()
        }),
        Some(NotifyDrop::Cooldown)
    );
}

#[test]
fn the_window_is_exclusive_at_its_edge() {
    let now = 1_000_000.0;
    assert_eq!(
        admit_notice(&NotifyDecision {
            last_at: Some(now - NOTIFY_COOLDOWN_MS),
            now,
            ..decision()
        }),
        None
    );
}

#[test]
fn a_clock_that_stepped_backwards_is_measured_by_distance_not_sign() {
    let now = 1_000_000.0;
    assert_eq!(
        admit_notice(&NotifyDecision {
            last_at: Some(now + 2_000.0),
            now,
            ..decision()
        }),
        Some(NotifyDrop::Cooldown)
    );
    assert_eq!(
        admit_notice(&NotifyDecision {
            last_at: Some(now + 60.0 * 60.0 * 1000.0),
            now,
            ..decision()
        }),
        None
    );
}

// ------------------------------------------------------------------ upgrades

#[test]
fn a_needs_input_right_after_a_done_gets_through_the_cooldown() {
    let now = 1_000_000.0;
    assert_eq!(
        admit_notice(&NotifyDecision {
            kind: NotifyKind::NeedsInput,
            last_at: Some(now - 800.0),
            last_kind: Some(NotifyKind::Done),
            now,
            ..decision()
        }),
        None
    );
}

#[test]
fn the_upgrade_only_goes_one_way_and_only_once() {
    let now = 1_000_000.0;
    assert_eq!(
        admit_notice(&NotifyDecision {
            kind: NotifyKind::Done,
            last_at: Some(now - 800.0),
            last_kind: Some(NotifyKind::Done),
            now,
            ..decision()
        }),
        Some(NotifyDrop::Cooldown)
    );
    assert_eq!(
        admit_notice(&NotifyDecision {
            kind: NotifyKind::NeedsInput,
            last_at: Some(now - 800.0),
            last_kind: Some(NotifyKind::NeedsInput),
            now,
            ..decision()
        }),
        Some(NotifyDrop::Cooldown)
    );
    assert_eq!(
        admit_notice(&NotifyDecision {
            kind: NotifyKind::Done,
            last_at: Some(now - 800.0),
            last_kind: Some(NotifyKind::NeedsInput),
            now,
            ..decision()
        }),
        Some(NotifyDrop::Cooldown)
    );
}

#[test]
fn an_upgrade_still_respects_the_switches_and_the_screen() {
    let now = 1_000_000.0;
    let settings = NotificationSettings {
        needs_input: false,
        ..NotificationSettings::default()
    };
    assert_eq!(
        admit_notice(&NotifyDecision {
            settings,
            kind: NotifyKind::NeedsInput,
            last_at: Some(now - 800.0),
            last_kind: Some(NotifyKind::Done),
            now,
            ..decision()
        }),
        Some(NotifyDrop::KindOff)
    );
    assert_eq!(
        admit_notice(&NotifyDecision {
            kind: NotifyKind::NeedsInput,
            last_at: Some(now - 800.0),
            last_kind: Some(NotifyKind::Done),
            on_screen: true,
            now,
            ..decision()
        }),
        Some(NotifyDrop::OnScreen)
    );
}

#[test]
fn upgrade_only_applies_inside_the_cooldown_window() {
    let now = 1_000_000.0;
    // Outside the window the cooldown does not fire, so the upgrade branch is
    // irrelevant and the notice goes through anyway.
    assert_eq!(
        admit_notice(&NotifyDecision {
            kind: NotifyKind::NeedsInput,
            last_at: Some(now - NOTIFY_COOLDOWN_MS),
            last_kind: Some(NotifyKind::Done),
            now,
            ..decision()
        }),
        None
    );
}

#[test]
fn cooldown_constant_is_five_seconds() {
    assert_eq!(NOTIFY_COOLDOWN_MS, 5000.0);
}

#[test]
fn serde_names_match_the_frontend_wire_values() {
    let json = serde_json::to_string(&NotifyKind::NeedsInput).unwrap();
    assert_eq!(json, "\"needs-input\"");
    let json = serde_json::to_string(&NotifyDrop::KindOff).unwrap();
    assert_eq!(json, "\"kind-off\"");
    let settings: NotificationSettings = serde_json::from_str(
        r#"{"enabled":true,"taskComplete":true,"needsInput":true,"desktop":true,"flashWindow":true,"sound":"ding","volume":80}"#,
    )
    .unwrap();
    assert_eq!(settings, NotificationSettings::default());
}
