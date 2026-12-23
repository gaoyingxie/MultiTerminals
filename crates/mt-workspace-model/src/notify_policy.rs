//! Whether a tab that needs the reader is allowed to interrupt them.
//!
//! Pure port of `src/renderer/notify-policy.ts`. Four gates, in this order:
//! master switch, per-kind switch, already looking at it, cooldown.

use serde::{Deserialize, Serialize};

/// How long one session must stay quiet after it has once interrupted you.
pub const NOTIFY_COOLDOWN_MS: f64 = 5000.0;

/// The two things worth interrupting a person for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotifyKind {
    Done,
    NeedsInput,
}

/// Why an interruption was dropped. `admit_notice` returning `None` means go ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotifyDrop {
    Off,
    KindOff,
    OnScreen,
    Cooldown,
}

/// The switches `admitNotice` reads. Shipped defaults have all three on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationSettings {
    pub enabled: bool,
    pub task_complete: bool,
    pub needs_input: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            task_complete: true,
            needs_input: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NotifyDecision {
    pub settings: NotificationSettings,
    pub kind: NotifyKind,
    /// Is this tab on the screen in front of the reader? (active tab AND window
    /// in front AND not minimised — passed in, not recomputed.)
    pub on_screen: bool,
    /// When this session last interrupted the reader, or `None` if never.
    pub last_at: Option<f64>,
    /// What that interruption was about.
    pub last_kind: Option<NotifyKind>,
    /// Current clock in milliseconds.
    pub now: f64,
}

/// `None` when the notice should be delivered, otherwise the gate that closed.
pub fn admit_notice(decision: &NotifyDecision) -> Option<NotifyDrop> {
    let NotifyDecision {
        settings,
        kind,
        on_screen,
        last_at,
        last_kind,
        now,
    } = decision;
    if !settings.enabled {
        return Some(NotifyDrop::Off);
    }
    if *kind == NotifyKind::Done && !settings.task_complete {
        return Some(NotifyDrop::KindOff);
    }
    if *kind == NotifyKind::NeedsInput && !settings.needs_input {
        return Some(NotifyDrop::KindOff);
    }
    // Looking at the tab you were told about is not a ban on all news: the
    // cooldown below is per session, and this gate is per session too.
    if *on_screen {
        return Some(NotifyDrop::OnScreen);
    }
    // `abs` rather than `now - last_at`: a clock that stepped backwards must not
    // silence a session until the wall clock catches up again.
    if let Some(last_at) = last_at {
        if (now - last_at).abs() < NOTIFY_COOLDOWN_MS {
            // The one upgrade: "it finished" followed by "it is waiting on you"
            // is one moment described twice, and the second description is the
            // true one.
            if *kind == NotifyKind::NeedsInput && *last_kind == Some(NotifyKind::Done) {
                return None;
            }
            return Some(NotifyDrop::Cooldown);
        }
    }
    None
}
