//! Rewind confirmation state and result notes (old `chat-view.ts` `rewindTo`).
//!
//! Neither Pi's fork nor Claude's transcript cut is undoable from the chat, so
//! the UI asks first. Claude's checkpoints can also restore the working tree;
//! Pi's fork only branches the conversation. These helpers keep that decision
//! and its receipts out of the GPUI layer so every branch is testable.

use super::fork::RewindFileChoice;

/// The dialog's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewindOutcome {
    KeepFiles,
    RevertFiles,
    Cancel,
}

/// One button the dialog offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindButton {
    pub label: &'static str,
    pub outcome: RewindOutcome,
    pub primary: bool,
    pub danger: bool,
}

/// One confirmation dialog for rewinding to a user message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindDialog {
    pub message_index: usize,
    /// The message text that goes back into the composer.
    pub prompt_text: String,
    /// How many user questions are dropped (including this one).
    pub dropped_count: usize,
    /// True only when Claude reported a checkpoint that can revert files.
    pub can_revert_files: bool,
    pub title: String,
}

impl RewindDialog {
    pub fn new(
        message_index: usize,
        prompt_text: impl Into<String>,
        dropped_count: usize,
        can_revert_files: bool,
    ) -> Self {
        Self {
            message_index,
            prompt_text: prompt_text.into(),
            dropped_count,
            can_revert_files,
            title: "Rewind to this message?".into(),
        }
    }

    /// The body sentence (old `note`, plus the file-changes sentence).
    pub fn note(&self) -> String {
        let dropped = if self.dropped_count > 1 {
            format!(" ({} questions)", self.dropped_count)
        } else {
            String::new()
        };
        let base = format!(
            "This message and everything after it are dropped from the session{dropped}; the text goes back to the composer for editing and resending."
        );
        if self.can_revert_files {
            format!(
                "{base} File changes on disk can be kept, or reverted along with this rewind to the state before this message."
            )
        } else {
            format!("{base} File changes on disk are kept.")
        }
    }

    /// The buttons in the old dialog's order.
    pub fn buttons(&self) -> Vec<RewindButton> {
        if self.can_revert_files {
            vec![
                RewindButton { label: "Keep file changes", outcome: RewindOutcome::KeepFiles, primary: true, danger: false },
                RewindButton { label: "Discard file changes", outcome: RewindOutcome::RevertFiles, primary: false, danger: true },
                RewindButton { label: "Cancel", outcome: RewindOutcome::Cancel, primary: false, danger: false },
            ]
        } else {
            vec![
                RewindButton { label: "Rewind", outcome: RewindOutcome::KeepFiles, primary: true, danger: false },
                RewindButton { label: "Cancel", outcome: RewindOutcome::Cancel, primary: false, danger: false },
            ]
        }
    }

    /// Resolve an outcome; `Cancel` is `None`, and `RevertFiles` is refused when
    /// the dialog never offered it.
    pub fn decide(&self, outcome: RewindOutcome) -> Option<RewindFileChoice> {
        match outcome {
            RewindOutcome::Cancel => None,
            RewindOutcome::KeepFiles => Some(RewindFileChoice::Keep),
            RewindOutcome::RevertFiles if self.can_revert_files => Some(RewindFileChoice::Revert),
            RewindOutcome::RevertFiles => None,
        }
    }
}

/// The receipt after a `rewind_files` answer (old `restoredNote` / failure note).
pub fn restore_files_note(
    can_rewind: bool,
    files_changed: usize,
    error: Option<&str>,
) -> Result<String, String> {
    if !can_rewind {
        return Err(match error {
            Some(error) => format!("No file changes to restore: {error}"),
            None => "No file changes to restore.".to_string(),
        });
    }
    Ok(if files_changed == 0 {
        "The files already match that state.".to_string()
    } else {
        format!("Restored {files_changed} files.")
    })
}

/// Old `rewindTo` catch note when the `rewind_files` control request itself
/// failed (transport error / refused response), distinct from a successful
/// answer with `canRewind: false` (which uses `No file changes to restore…`).
pub fn restoring_files_failed_note(error: &str) -> String {
    let error = error.trim();
    let error = if error.is_empty() { "request failed" } else { error };
    format!("Restoring files failed: {error}")
}

/// The note shown when the clicked row is still an optimistic pending input
/// (old `row.pending === true` check before the dialog).
pub fn pending_row_rewind_note() -> &'static str {
    "This question has not been picked up by the agent yet; you can rewind once the turn starts."
}


/// The note the dialog shows when the user cancels or chooses an unavailable
/// option (empty string means nothing to announce).
pub fn invalid_choice_note(can_revert_files: bool, outcome: RewindOutcome) -> Option<&'static str> {
    if outcome == RewindOutcome::RevertFiles && !can_revert_files {
        Some("Rewinding files is not available for this session.")
    } else {
        None
    }
}


/// The notice old `chat-view.ts` shows when no turn maps to the clicked row.
pub fn codex_missing_turn_notice(rewind: bool) -> &'static str {
    if rewind {
        "Could not find the turn to rewind to."
    } else {
        "Could not find the fork point for this reply."
    }
}


/// The ready notice when a Pi two-hop fork boots (`applyBootFork`).
pub fn boot_fork_ready_line(id: &str, boot: &super::fork::BootFork) -> Option<String> {
    if boot.from.trim().is_empty() || boot.entry_id.trim().is_empty() {
        return None;
    }
    Some(super::fork::boot_fork_command(id, boot))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fork::BootFork;

    #[test]
    fn dialog_without_checkpoint_offers_two_way_rewind() {
        let dialog = RewindDialog::new(3, "question", 1, false);
        assert_eq!(dialog.title, "Rewind to this message?");
        assert_eq!(
            dialog.note(),
            "This message and everything after it are dropped from the session; the text goes back to the composer for editing and resending. File changes on disk are kept."
        );
        let buttons = dialog.buttons();
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[0].label, "Rewind");
        assert!(buttons[0].primary);
        assert_eq!(buttons[1].label, "Cancel");
        assert_eq!(dialog.decide(RewindOutcome::KeepFiles), Some(RewindFileChoice::Keep));
        assert_eq!(dialog.decide(RewindOutcome::Cancel), None);
        // Revert was never offered, so deciding it is refused.
        assert_eq!(dialog.decide(RewindOutcome::RevertFiles), None);
    }

    #[test]
    fn dialog_with_checkpoint_offers_three_way_and_counts_questions() {
        let dialog = RewindDialog::new(4, "question", 3, true);
        assert!(dialog.note().contains("dropped from the session (3 questions);"));
        assert!(dialog.note().ends_with("File changes on disk can be kept, or reverted along with this rewind to the state before this message."));
        let buttons = dialog.buttons();
        let labels: Vec<&str> = buttons.iter().map(|b| b.label).collect();
        assert_eq!(labels, vec!["Keep file changes", "Discard file changes", "Cancel"]);
        assert!(buttons[1].danger);
        assert!(!buttons[1].primary);
        assert_eq!(dialog.decide(RewindOutcome::RevertFiles), Some(RewindFileChoice::Revert));
    }

    #[test]
    fn restore_files_receipts_match_old_wording() {
        assert_eq!(restore_files_note(true, 0, None), Ok("The files already match that state.".into()));
        assert_eq!(restore_files_note(true, 3, None), Ok("Restored 3 files.".into()));
        assert_eq!(restore_files_note(false, 0, None), Err("No file changes to restore.".into()));
        assert_eq!(
            restore_files_note(false, 0, Some("File rewinding is not enabled.")),
            Err("No file changes to restore: File rewinding is not enabled.".into())
        );
    }

    #[test]
    fn restore_failed_and_pending_notes_match_old_wording() {
        assert_eq!(
            restoring_files_failed_note("boom"),
            "Restoring files failed: boom"
        );
        assert_eq!(
            restoring_files_failed_note("  "),
            "Restoring files failed: request failed"
        );
        assert_eq!(
            pending_row_rewind_note(),
            "This question has not been picked up by the agent yet; you can rewind once the turn starts."
        );
    }

    #[test]
    fn invalid_choice_note_only_for_unavailable_revert() {
        assert_eq!(invalid_choice_note(false, RewindOutcome::RevertFiles), Some("Rewinding files is not available for this session."));
        assert_eq!(invalid_choice_note(true, RewindOutcome::RevertFiles), None);
        assert_eq!(invalid_choice_note(false, RewindOutcome::KeepFiles), None);
    }


    #[test]
    fn missing_turn_notices_match_old_strings() {
        assert_eq!(codex_missing_turn_notice(true), "Could not find the turn to rewind to.");
        assert_eq!(codex_missing_turn_notice(false), "Could not find the fork point for this reply.");
    }

    #[test]
    fn boot_fork_ready_line_requires_source_and_entry() {
        let boot = BootFork { from: "source".into(), entry_id: "entry-1".into(), text: "hello".into() };
        let line = boot_fork_ready_line("fork-1", &boot).unwrap();
        assert!(line.contains("\"type\":\"fork\""));
        assert!(line.contains("fork-1"));
        assert!(line.contains("entry-1"));
        let empty = BootFork { from: " ".into(), entry_id: "e".into(), text: String::new() };
        assert!(boot_fork_ready_line("fork-1", &empty).is_none());
        let no_entry = BootFork { from: "s".into(), entry_id: String::new(), text: String::new() };
        assert!(boot_fork_ready_line("fork-1", &no_entry).is_none());
    }
}
