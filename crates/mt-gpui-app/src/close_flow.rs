//! Close / exit confirmation and single-instance launch rules.
//!
//! Two pieces of 0.9.9 behaviour live here so they are testable without a
//! window:
//!
//! - the close prompt: closing the window leaves daemon terminals running by
//!   default, so the user is asked whether to keep or end them (Cancel leaves
//!   everything untouched), with the duplicate-press handling from the Tauri
//!   `App::claim_close` state machine;
//! - the single-instance gate: normal launches claim the data directory before
//!   building a window, while smoke/headless/fixture launches never do (so test
//!   suites can run beside a developer's instance).

use std::path::Path;
use std::time::{Duration, Instant};

use mt_core::single_instance::{self, Guard, Instance};
use mt_core::types::CloseAnswer;

/// How soon after the question another close request still counts as the same
/// press (Windows delivers one X click as two `CloseRequested` events ~2ms
/// apart). Mirrors `mt-core`'s old Tauri `DUPLICATE_CLOSE`.
pub const DUPLICATE_CLOSE: Duration = Duration::from_millis(500);

/// One button of the close confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseOption {
    pub label: String,
    pub answer: CloseAnswer,
    pub primary: bool,
    pub danger: bool,
}

impl CloseOption {
    fn new(label: &str, answer: CloseAnswer, primary: bool, danger: bool) -> Self {
        Self { label: label.to_string(), answer, primary, danger }
    }
}

/// The modal shown when the window is closed (or Exit is chosen) while work is
/// still running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosePrompt {
    pub title: String,
    pub note: String,
    pub options: Vec<CloseOption>,
    /// Running daemon sessions the prompt was built for.
    pub running_terminals: usize,
    /// Chat answers that were still being written.
    pub working_answers: usize,
}

impl ClosePrompt {
    pub fn option_for(&self, answer: CloseAnswer) -> Option<&CloseOption> { self.options.iter().find(|o| o.answer == answer) }
}

/// Build the 0.9.9 close prompt. `None` means nothing is running, so the window
/// can close immediately with the daemon sessions kept alive.
pub fn close_prompt(running_terminals: usize, working_answers: usize) -> Option<ClosePrompt> {
    if running_terminals == 0 && working_answers == 0 { return None; }
    if running_terminals == 0 {
        let answer_word = if working_answers == 1 {
            "An answer is".to_string()
        } else {
            format!("{working_answers} answers are")
        };
        return Some(ClosePrompt {
            title: "Close while an answer is running?".to_string(),
            note: format!(
                "{answer_word} still being written. Closing ends the chat process; \
                 the conversation can be resumed on the next launch."
            ),
            options: vec![
                CloseOption::new("Close", CloseAnswer::Keep, false, true),
                CloseOption::new("Cancel", CloseAnswer::Cancel, false, false),
            ],
            running_terminals,
            working_answers,
        });
    }
    let terminal_sentence = if running_terminals == 1 {
        "A terminal is still running.".to_string()
    } else {
        format!("{running_terminals} terminals are still running.")
    };
    let chat_note = if working_answers == 0 {
        String::new()
    } else if working_answers == 1 {
        " A chat answer is still being written; closing ends those as well.".to_string()
    } else {
        format!(
            " {working_answers} chat answers are still being written; closing ends those as well."
        )
    };
    Some(ClosePrompt {
        title: "End the running terminals?".to_string(),
        note: format!(
            "{terminal_sentence} Keeping them leaves every shell going and picks them up \
             again on the next launch.{chat_note}"
        ),
        options: vec![
            CloseOption::new("Keep terminals", CloseAnswer::Keep, true, false),
            CloseOption::new("End terminals", CloseAnswer::Kill, false, true),
            CloseOption::new("Cancel", CloseAnswer::Cancel, false, false),
        ],
        running_terminals,
        working_answers,
    })
}

/// Build the close prompt: an active agent host asks quit-vs-keep-background,
/// otherwise the existing terminal/answer prompt applies.
pub fn close_prompt_with_host(running: usize, working: usize, agent_host: bool) -> Option<ClosePrompt> {
    if !agent_host { return close_prompt(running, working); }
    let mut note = String::from(
        "The background agent host (mt-agent-host) is running. Keep running in background closes this window and leaves the host and its background tasks running; Quit completely stops the agent host, background tasks and terminals.",
    );
    if running == 1 { note.push_str(" A terminal is also running."); }
    else if running > 1 { note.push_str(&format!(" {running} terminals are also running.")); }
    if working == 1 { note.push_str(" A chat answer is still being written."); }
    else if working > 1 { note.push_str(&format!(" {working} chat answers are still being written.")); }
    Some(ClosePrompt {
        title: "Quit completely or keep running in background?".to_string(),
        note,
        options: vec![
            CloseOption::new("Keep running in background", CloseAnswer::Keep, true, false),
            CloseOption::new("Quit completely", CloseAnswer::Kill, false, true),
            CloseOption::new("Cancel", CloseAnswer::Cancel, false, false),
        ],
        running_terminals: running, working_answers: working,
    })
}

/// Smoke and headless launches never block window close on a prompt.
pub fn skip_close_prompt(smoke: bool, headless: bool) -> bool { smoke || headless }

/// What a close decision means for the session state and the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Close the window without touching daemon sessions (detach).
    KeepAndClose,
    /// End every daemon session, then close.
    KillAndClose,
    /// Leave everything as it is; the next X asks again.
    Cancel,
}

pub fn close_action(answer: CloseAnswer) -> CloseAction {
    match answer {
        CloseAnswer::Keep => CloseAction::KeepAndClose,
        CloseAnswer::Kill => CloseAction::KillAndClose,
        CloseAnswer::Cancel => CloseAction::Cancel,
    }
}

/// The shell's answer to a window-close request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAsk {
    /// Nothing asked yet: prevent the close and show the prompt (or allow the
    /// close when nothing is running).
    Ask,
    /// The duplicate half of the same press: prevent the close, ask nothing.
    AlreadyAsking,
    /// Let the window close (the user insisted, or the close was approved).
    Close,
}

/// Duplicate-press state machine ported from the Tauri shell's `claim_close`.
#[derive(Debug, Default)]
pub struct CloseController {
    closing: bool,
    asked_at: Option<Instant>,
}

impl CloseController {
    pub fn new() -> Self { Self::default() }

    pub fn claim_close(&mut self) -> CloseAsk { self.claim_close_at(Instant::now()) }

    pub fn claim_close_at(&mut self, now: Instant) -> CloseAsk {
        if self.closing {
            return CloseAsk::Close;
        }
        match self.asked_at {
            None => {
                self.asked_at = Some(now);
                CloseAsk::Ask
            }
            Some(at) if now.saturating_duration_since(at) < DUPLICATE_CLOSE => {
                CloseAsk::AlreadyAsking
            }
            Some(_) => CloseAsk::Close,
        }
    }

    /// Record that the close was agreed to, so the next request closes instead
    /// of asking again.
    pub fn allow_close(&mut self) { self.closing = true; }

    /// Cancel: forget the question so the next X asks again.
    pub fn release_close(&mut self) { self.closing = false; self.asked_at = None; }

    pub fn is_closing(&self) -> bool { self.closing }
}

/// Whether this launch participates in single-instance locking at all.
/// Smoke, headless and fixture launches are isolated test runs and must never
/// steal focus from (or exit because of) a real instance.
pub fn uses_single_instance(smoke: bool, headless: bool, fixture: bool) -> bool { !smoke && !headless && !fixture }

/// Result of the launch-time single-instance gate.
pub enum SingleInstanceOutcome {
    /// Isolated launch: no lock was taken.
    Skip,
    /// This process owns the data directory. The guard is leaked by `run`.
    First(Box<Guard>),
    /// Another instance owns it and has been asked to come forward; this process
    /// should exit before creating any window.
    ActivateExisting,
}

/// Claim `data_dir` for a normal launch, or ask the running instance to show
/// itself. Smoke/headless/fixture launches return `Skip` without touching any
/// kernel object.
pub fn acquire_single_instance(
    smoke: bool,
    headless: bool,
    fixture: bool,
    data_dir: &Path,
) -> SingleInstanceOutcome {
    if !uses_single_instance(smoke, headless, fixture) { return SingleInstanceOutcome::Skip; }
    match single_instance::claim(data_dir) {
        Instance::First(guard) => SingleInstanceOutcome::First(guard),
        Instance::AlreadyRunning => { let _ = single_instance::signal_existing(data_dir); SingleInstanceOutcome::ActivateExisting }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn unique_dir(tag: &str) -> std::path::PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "mt-gpui-close-{tag}-{}-{n}",
            std::process::id()
        ))
    }

    #[test]
    fn nothing_running_closes_without_a_prompt() {
        assert!(close_prompt(0, 0).is_none());
        assert_eq!(close_action(CloseAnswer::Keep), CloseAction::KeepAndClose);
    }

    #[test]
    fn running_terminals_prompt_offers_keep_end_cancel() {
        let prompt = close_prompt(2, 0).expect("prompt");
        assert_eq!(prompt.title, "End the running terminals?");
        assert!(prompt.note.contains("2 terminals are still running."));
        assert!(prompt.note.contains("picks them up again on the next launch"));
        let labels: Vec<&str> = prompt.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Keep terminals", "End terminals", "Cancel"]);
        assert!(prompt.options[0].primary);
        assert_eq!(prompt.options[0].answer, CloseAnswer::Keep);
        assert!(prompt.options[1].danger);
        assert_eq!(prompt.options[1].answer, CloseAnswer::Kill);
        assert_eq!(prompt.options[2].answer, CloseAnswer::Cancel);
    }

    #[test]
    fn singular_terminal_wording() {
        let prompt = close_prompt(1, 0).expect("prompt");
        assert!(prompt.note.starts_with("A terminal is still running."));
    }

    #[test]
    fn working_answers_only_prompt_has_close_and_cancel() {
        let prompt = close_prompt(0, 1).expect("prompt");
        assert_eq!(prompt.title, "Close while an answer is running?");
        assert!(prompt.note.contains("An answer is still being written"));
        let labels: Vec<&str> = prompt.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(labels, ["Close", "Cancel"]);
        let plural = close_prompt(0, 3).expect("prompt");
        assert!(plural.note.starts_with("3 answers are still being written"));
    }

    #[test]
    fn prompt_mentions_chat_answers_beside_terminals() {
        let prompt = close_prompt(2, 1).expect("prompt");
        assert!(prompt.note.contains("A chat answer is still being written"));
        let prompt = close_prompt(2, 4).expect("prompt");
        assert!(prompt.note.contains("4 chat answers are still being written"));
    }

    #[test]
    fn prompt_answers_map_to_close_actions() {
        assert_eq!(close_action(CloseAnswer::Keep), CloseAction::KeepAndClose);
        assert_eq!(close_action(CloseAnswer::Kill), CloseAction::KillAndClose);
        assert_eq!(close_action(CloseAnswer::Cancel), CloseAction::Cancel);
        let prompt = close_prompt(1, 0).unwrap();
        assert!(prompt.option_for(CloseAnswer::Keep).is_some());
        assert!(prompt.option_for(CloseAnswer::Kill).is_some());
        assert!(prompt.option_for(CloseAnswer::Cancel).is_some());
    }

    #[test]
    fn close_controller_ask_then_duplicate_then_insist() {
        let mut c = CloseController::new();
        let t0 = Instant::now();
        assert_eq!(c.claim_close_at(t0), CloseAsk::Ask);
        assert_eq!(
            c.claim_close_at(t0 + Duration::from_millis(100)),
            CloseAsk::AlreadyAsking
        );
        assert_eq!(
            c.claim_close_at(t0 + Duration::from_millis(600)),
            CloseAsk::Close
        );
    }

    #[test]
    fn close_controller_allow_and_release() {
        let mut c = CloseController::new();
        c.claim_close();
        c.allow_close();
        assert!(c.is_closing());
        assert_eq!(c.claim_close(), CloseAsk::Close);

        c.release_close();
        assert!(!c.is_closing());
        assert_eq!(c.claim_close(), CloseAsk::Ask);
    }

    #[test]
    fn single_instance_is_skipped_for_isolated_launches() {
        assert!(!uses_single_instance(true, false, false));
        assert!(!uses_single_instance(false, true, false));
        assert!(!uses_single_instance(false, false, true));
        assert!(uses_single_instance(false, false, false));

        let dir = unique_dir("skip");
        assert!(matches!(
            acquire_single_instance(true, false, false, &dir),
            SingleInstanceOutcome::Skip
        ));
        assert!(matches!(
            acquire_single_instance(false, true, false, &dir),
            SingleInstanceOutcome::Skip
        ));
        assert!(matches!(
            acquire_single_instance(false, false, true, &dir),
            SingleInstanceOutcome::Skip
        ));
    }

    #[test]
    fn normal_launch_claims_and_second_launch_signals_the_first() {
        let dir = unique_dir("claim");
        let first = acquire_single_instance(false, false, false, &dir);
        let guard = match first {
            SingleInstanceOutcome::First(guard) => guard,
            _ => panic!("first launch must own the data directory"),
        };
        assert!(matches!(
            acquire_single_instance(false, false, false, &dir),
            SingleInstanceOutcome::ActivateExisting
        ));
        // Releasing the guard frees the claim again (crash needs no cleanup).
        drop(guard);
        assert!(matches!(
            acquire_single_instance(false, false, false, &dir),
            SingleInstanceOutcome::First(_)
        ));
    }

    #[test]
    fn different_data_directories_do_not_collide() {
        let dir_a = unique_dir("dir-a");
        let dir_b = unique_dir("dir-b");
        let a = acquire_single_instance(false, false, false, &dir_a);
        let b = acquire_single_instance(false, false, false, &dir_b);
        assert!(matches!(a, SingleInstanceOutcome::First(_)));
        assert!(matches!(b, SingleInstanceOutcome::First(_)));
    }

    #[test]
    fn agent_host_prompt_offers_keep_background_quit_and_cancel() {
        let prompt = close_prompt_with_host(0, 0, true).expect("host prompt");
        assert_eq!(prompt.title, "Quit completely or keep running in background?");
        assert!(prompt.note.contains("mt-agent-host"));
        let labels: Vec<&str> = prompt.options.iter().map(|o| o.label.as_str()).collect();
        assert_eq!(
            labels,
            ["Keep running in background", "Quit completely", "Cancel"]
        );
        assert!(prompt.options[0].primary);
        assert_eq!(prompt.options[0].answer, CloseAnswer::Keep);
        assert!(prompt.options[1].danger);
        assert_eq!(prompt.options[1].answer, CloseAnswer::Kill);
        assert_eq!(prompt.options[2].answer, CloseAnswer::Cancel);
        assert_eq!(
            close_action(prompt.options[0].answer),
            CloseAction::KeepAndClose
        );
        assert_eq!(
            close_action(prompt.options[1].answer),
            CloseAction::KillAndClose
        );
        assert_eq!(close_action(prompt.options[2].answer), CloseAction::Cancel);
    }

    #[test]
    fn agent_host_prompt_mentions_terminals_and_answers() {
        let prompt = close_prompt_with_host(2, 1, true).expect("host prompt");
        assert!(prompt.note.contains("2 terminals are also running."));
        assert!(prompt.note.contains("A chat answer is still being written."));
        assert_eq!(prompt.running_terminals, 2);
        assert_eq!(prompt.working_answers, 1);
        let singular = close_prompt_with_host(1, 3, true).expect("host prompt");
        assert!(singular.note.contains("A terminal is also running."));
        assert!(singular.note.contains("3 chat answers are still being written."));
    }

    #[test]
    fn no_agent_host_keeps_existing_prompt_rules() {
        assert!(close_prompt_with_host(0, 0, false).is_none());
        assert_eq!(
            close_prompt_with_host(2, 1, false),
            close_prompt(2, 1)
        );
    }

    #[test]
    fn smoke_and_headless_skip_the_close_prompt() {
        assert!(skip_close_prompt(true, false));
        assert!(skip_close_prompt(false, true));
        assert!(skip_close_prompt(true, true));
        assert!(!skip_close_prompt(false, false));
    }

    #[test]
    fn cancel_releases_controller_for_next_ask() {
        let mut controller = CloseController::new();
        let prompt = close_prompt_with_host(0, 0, true).expect("host prompt");
        assert_eq!(controller.claim_close(), CloseAsk::Ask);
        assert_eq!(close_action(CloseAnswer::Cancel), CloseAction::Cancel);
        assert_eq!(prompt.options.last().map(|o| o.answer), Some(CloseAnswer::Cancel));
        controller.release_close();
        assert_eq!(controller.claim_close(), CloseAsk::Ask);
    }
}
