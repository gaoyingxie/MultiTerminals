//! Terminal agent-status mapping for tab/sidebar badges and attention toasts.
//!
//! The terminal crate's `AgentStatusTracker` already decides busy / attention /
//! done; the shell owns how those map onto the UI and notification policy. The
//! helpers here are pure so they can be tested without a window.

use mt_gpui_shell::notifications::NotifyKind;
use mt_gpui_terminal::AgentStatusSnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentBadgeKind {
    Idle,
    Working,
    NeedsInput,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentBadge {
    pub kind: AgentBadgeKind,
    /// Short English text for the tab/sidebar row, or `None` when idle.
    pub text: Option<&'static str>,
}

/// Map a snapshot onto the compact badge shown beside a tab/session title.
pub fn badge(snapshot: &AgentStatusSnapshot) -> AgentBadge {
    if snapshot.attention {
        AgentBadge {
            kind: AgentBadgeKind::NeedsInput,
            text: Some("needs input"),
        }
    } else if snapshot.busy {
        AgentBadge {
            kind: AgentBadgeKind::Working,
            text: Some("working"),
        }
    } else if snapshot.done {
        AgentBadge {
            kind: AgentBadgeKind::Done,
            text: Some("done"),
        }
    } else {
        AgentBadge {
            kind: AgentBadgeKind::Idle,
            text: None,
        }
    }
}

/// Human-readable tooltip line for a snapshot (label/command/base title).
pub fn tooltip_line(snapshot: &AgentStatusSnapshot, base_title: &str) -> String {
    let badge = badge(snapshot);
    let state = badge.text.unwrap_or("idle");
    let agent = snapshot
        .command
        .as_deref()
        .or(snapshot.label.as_deref())
        .unwrap_or("");
    if agent.is_empty() {
        format!("{base_title} — {state}")
    } else {
        format!("{base_title} — {agent} — {state}")
    }
}

/// A notification edge raised by a new snapshot compared with the previous one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSignal {
    pub kind: NotifyKind,
    pub title: String,
    pub body: String,
}

/// Compare two snapshots and return the attention edges that should be sent
/// through the notification policy. Only false->true transitions count, so a
/// re-emitted title update with the same flags does not ring twice.
pub fn signals(
    previous: Option<&AgentStatusSnapshot>,
    next: &AgentStatusSnapshot,
    base_title: &str,
) -> Vec<AgentSignal> {
    let was_attention = previous.map(|p| p.attention).unwrap_or(false);
    let was_done = previous.map(|p| p.done).unwrap_or(false);
    let agent = next
        .label
        .as_deref()
        .or(next.command.as_deref())
        .unwrap_or(base_title);
    let mut out = Vec::new();
    if next.attention && !was_attention {
        out.push(AgentSignal {
            kind: NotifyKind::NeedsInput,
            title: format!("{base_title} needs input"),
            body: format!("{agent} is waiting for an answer"),
        });
    }
    if next.done && !was_done {
        out.push(AgentSignal {
            kind: NotifyKind::Done,
            title: format!("{base_title} finished"),
            body: format!("{agent} finished its task"),
        });
    }
    out
}

/// Whether a session should count as "looking at" for the terminal's
/// busy->idle bell suppression: its surface is visible, the window is in front,
/// and it is the active session.
pub fn is_looking_at(
    active_tab_is_terminal: bool,
    window_focused: bool,
    active_session: Option<&str>,
    session_id: &str,
) -> bool {
    active_tab_is_terminal && window_focused && active_session == Some(session_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_gpui_terminal::{AgentTitleState, ProgramStatus};

    fn snap(busy: bool, attention: bool, done: bool) -> AgentStatusSnapshot {
        AgentStatusSnapshot {
            busy,
            attention,
            done,
            label: Some("Task".into()),
            command: Some("pi".into()),
            title_state: None,
            program_status: None,
        }
    }

    #[test]
    fn badge_prefers_attention_then_busy_then_done() {
        assert_eq!(badge(&snap(true, true, true)).kind, AgentBadgeKind::NeedsInput);
        assert_eq!(badge(&snap(true, false, true)).kind, AgentBadgeKind::Working);
        assert_eq!(badge(&snap(false, false, true)).kind, AgentBadgeKind::Done);
        assert_eq!(badge(&snap(false, false, false)).kind, AgentBadgeKind::Idle);
    }

    #[test]
    fn idle_badge_has_no_text_but_tooltip_still_names_base() {
        let idle = snap(false, false, false);
        assert_eq!(badge(&idle).text, None);
        assert!(tooltip_line(&idle, "Terminal 1").contains("Terminal 1"));
        assert!(tooltip_line(&idle, "Terminal 1").contains("idle"));
    }

    #[test]
    fn tooltip_includes_agent_and_state() {
        let line = tooltip_line(&snap(true, false, false), "Build");
        assert!(line.contains("Build"));
        assert!(line.contains("pi"));
        assert!(line.contains("working"));
    }

    #[test]
    fn signals_only_fire_on_false_to_true_edges() {
        let busy = snap(true, false, false);
        let attention = snap(true, true, false);
        let done = snap(false, false, true);
        assert!(signals(None, &busy, "T").is_empty());
        let s = signals(Some(&busy), &attention, "T");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].kind, NotifyKind::NeedsInput);
        assert!(signals(Some(&attention), &attention, "T").is_empty());
        let s = signals(Some(&busy), &done, "T");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].kind, NotifyKind::Done);
        assert!(signals(Some(&done), &done, "T").is_empty());
    }

    #[test]
    fn signals_handle_done_and_attention_together() {
        let next = snap(false, true, true);
        let s = signals(None, &next, "T");
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].kind, NotifyKind::NeedsInput);
        assert_eq!(s[1].kind, NotifyKind::Done);
        assert!(s[0].title.contains("T"));
        assert!(s[0].body.contains("Task"));
    }

    #[test]
    fn signals_fall_back_to_base_title_without_label() {
        let mut next = snap(false, false, true);
        next.label = None;
        next.command = None;
        let s = signals(None, &next, "Shell");
        assert_eq!(s.len(), 1);
        assert!(s[0].body.contains("Shell"));
    }

    #[test]
    fn looking_at_requires_terminal_visible_focused_and_active() {
        assert!(is_looking_at(true, true, Some("s1"), "s1"));
        assert!(!is_looking_at(false, true, Some("s1"), "s1"));
        assert!(!is_looking_at(true, false, Some("s1"), "s1"));
        assert!(!is_looking_at(true, true, Some("s2"), "s1"));
        assert!(!is_looking_at(true, true, None, "s1"));
    }

    #[test]
    fn snapshot_types_stay_constructible_for_tests() {
        let _ = AgentTitleState {
            busy: false,
            ready: true,
            label: Some("x".into()),
        };
        let _ = ProgramStatus {
            state: "idle".into(),
            app: None,
            kind: None,
        };
    }
}
