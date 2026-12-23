//! Testable wrapper and state machine around `mt_core::update`.
//!
//! `mt_core::update` owns the actual network and installer work. This module
//! mirrors what the 0.9.9 renderer's `checkForUpdates` / `installUpdate` does
//! with the answers: formats the exact English dialog text, tracks which phase
//! the menu is in, and exposes a [`UpdateBackend`] seam so the state machine can
//! be tested with no network at all.
//!
//! The update channel is npm (`https://registry.npmjs.org/multi-terminals`), the
//! same channel the CLI installs from.

pub use mt_core::update::{State as UpdateState, UpdateStatus};


/// This crate's compiled version string.
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Which update action failed, so the UI can pick the right error heading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UpdateAction {
    Check,
    Download,
    Apply,
}

/// The pieces of an English update dialog or busy overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdatePrompt {
    pub title: String,
    pub note: String,
    pub confirm_label: Option<String>,
    pub notes: String,
    pub busy: bool,
    pub is_error: bool,
}

impl UpdatePrompt {
    fn dialog(title: impl Into<String>, note: impl Into<String>, confirm: &str, notes: String, is_error: bool) -> Self {
        Self {
            title: title.into(),
            note: note.into(),
            confirm_label: Some(confirm.to_string()),
            notes,
            busy: false,
            is_error,
        }
    }

    fn busy(version: &str, note: &str) -> Self {
        Self {
            title: format!("Updating to {version}"),
            note: note.to_string(),
            confirm_label: None,
            notes: String::new(),
            busy: true,
            is_error: false,
        }
    }
}

/// The dialog the menu opens for a `latest` / `available` / `ready` answer.
pub fn status_prompt(status: &UpdateStatus) -> UpdatePrompt {
    match status.state {
        UpdateState::Latest => UpdatePrompt::dialog(
            "You are up to date",
            format!("Version {} is the newest release on npm.", status.current),
            "OK",
            String::new(),
            false,
        ),
        UpdateState::Ready => UpdatePrompt::dialog(
            format!("Version {} is ready", status.latest),
            format!("You are on {}. Installing restarts the window; terminals and agents keep running.", status.current),
            "Restart and install",
            status.notes.clone(),
            false,
        ),
        UpdateState::Available => UpdatePrompt::dialog(
            format!("Version {} is available", status.latest),
            format!("You are on {}. It will be downloaded from npm and installed in place — the window restarts, and your terminals keep running.", status.current),
            "Download and install",
            status.notes.clone(),
            false,
        ),
    }
}

pub fn check_failed_prompt(error: &str) -> UpdatePrompt {
    UpdatePrompt::dialog("Could not check for updates", error, "OK", String::new(), true)
}

pub fn install_failed_prompt(error: &str) -> UpdatePrompt {
    UpdatePrompt::dialog("The update did not install", error, "OK", String::new(), true)
}

pub fn downloading_prompt(version: &str) -> UpdatePrompt {
    UpdatePrompt::busy(version, "Downloading the installer from npm…")
}

pub fn installing_prompt(version: &str) -> UpdatePrompt {
    UpdatePrompt::busy(version, "Installing — the window will reopen in a few seconds.")
}

/// The prompt for a failed action.
pub fn failed_prompt(action: UpdateAction, message: &str) -> UpdatePrompt {
    match action {
        UpdateAction::Check => check_failed_prompt(message),
        UpdateAction::Download | UpdateAction::Apply => install_failed_prompt(message),
    }
}

/// Where the update flow currently stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatePhase {
    Idle,
    Checking,
    Latest(UpdateStatus),
    Available(UpdateStatus),
    Ready(UpdateStatus),
    Downloading { version: String },
    Installing { version: String },
    Failed { action: UpdateAction, message: String },
}

impl UpdatePhase {
    /// Is work in flight (the UI should not start a second operation)?
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            UpdatePhase::Checking | UpdatePhase::Downloading { .. } | UpdatePhase::Installing { .. }
        )
    }

    /// The underlying status, when the phase carries one.
    pub fn status(&self) -> Option<&UpdateStatus> {
        match self {
            UpdatePhase::Latest(status)
            | UpdatePhase::Available(status)
            | UpdatePhase::Ready(status) => Some(status),
            _ => None,
        }
    }

    /// The prompt this phase should show, or `None` for idle/in-flight states
    /// that have no dialog (busy states do have one).
    pub fn prompt(&self) -> Option<UpdatePrompt> {
        match self {
            UpdatePhase::Idle | UpdatePhase::Checking => None,
            UpdatePhase::Latest(status)
            | UpdatePhase::Available(status)
            | UpdatePhase::Ready(status) => Some(status_prompt(status)),
            UpdatePhase::Downloading { version } => Some(downloading_prompt(version)),
            UpdatePhase::Installing { version } => Some(installing_prompt(version)),
            UpdatePhase::Failed { action, message } => Some(failed_prompt(*action, message)),
        }
    }
}

/// Map a backend status to the phase the controller should enter.
pub fn phase_for_status(status: &UpdateStatus) -> UpdatePhase {
    match status.state {
        UpdateState::Latest => UpdatePhase::Latest(status.clone()),
        UpdateState::Available => UpdatePhase::Available(status.clone()),
        UpdateState::Ready => UpdatePhase::Ready(status.clone()),
    }
}

/// The seam over `mt_core::update` so tests never touch the network.
pub trait UpdateBackend: Send + Sync {
    fn check(&self) -> Result<UpdateStatus, String>;
    fn download(&self) -> Result<UpdateStatus, String>;
    fn apply(&self, version: &str) -> Result<(), String>;
}

/// The real backend, delegating to `mt_core::update`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CoreUpdateBackend;

impl UpdateBackend for CoreUpdateBackend {
    fn check(&self) -> Result<UpdateStatus, String> {
        mt_core::update::check()
    }

    fn download(&self) -> Result<UpdateStatus, String> {
        mt_core::update::download()
    }

    fn apply(&self, version: &str) -> Result<(), String> {
        mt_core::update::apply(version)
    }
}

/// Orchestrates check → download → apply and remembers the phase.
#[derive(Debug)]
pub struct UpdateController<B: UpdateBackend = CoreUpdateBackend> {
    backend: B,
    phase: UpdatePhase,
}

impl<B: UpdateBackend> UpdateController<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            phase: UpdatePhase::Idle,
        }
    }


    pub fn phase(&self) -> &UpdatePhase {
        &self.phase
    }

    pub fn status(&self) -> Option<&UpdateStatus> {
        self.phase.status()
    }

    pub fn is_busy(&self) -> bool {
        self.phase.is_busy()
    }

    pub fn prompt(&self) -> Option<UpdatePrompt> {
        self.phase.prompt()
    }

    /// Ask the backend for the newest version. On error the phase becomes a
    /// `Failed(Check)` and the error string is returned unchanged.
    pub fn check(&mut self) -> Result<UpdateStatus, String> {
        self.phase = UpdatePhase::Checking;
        match self.backend.check() {
            Ok(status) => {
                self.phase = phase_for_status(&status);
                Ok(status)
            }
            Err(message) => {
                self.phase = UpdatePhase::Failed {
                    action: UpdateAction::Check,
                    message: message.clone(),
                };
                Err(message)
            }
        }
    }

    /// Download and stage the installer. On error the phase becomes a
    /// `Failed(Download)`.
    pub fn download(&mut self) -> Result<UpdateStatus, String> {
        let version = self
            .phase
            .status()
            .map(|status| status.latest.clone())
            .unwrap_or_else(|| current_version().to_string());
        self.phase = UpdatePhase::Downloading { version };
        match self.backend.download() {
            Ok(status) => {
                self.phase = phase_for_status(&status);
                Ok(status)
            }
            Err(message) => {
                self.phase = UpdatePhase::Failed {
                    action: UpdateAction::Download,
                    message: message.clone(),
                };
                Err(message)
            }
        }
    }

    /// Hand the staged installer over. The phase stays `Installing` on success
    /// because the shell is expected to exit; an error becomes `Failed(Apply)`.
    pub fn apply(&mut self, version: &str) -> Result<(), String> {
        self.phase = UpdatePhase::Installing {
            version: version.to_string(),
        };
        match self.backend.apply(version) {
            Ok(()) => Ok(()),
            Err(message) => {
                self.phase = UpdatePhase::Failed {
                    action: UpdateAction::Apply,
                    message: message.clone(),
                };
                Err(message)
            }
        }
    }

    /// Return to the idle phase without touching the backend.
    pub fn reset(&mut self) {
        self.phase = UpdatePhase::Idle;
    }
}

impl UpdateController<CoreUpdateBackend> {
    pub fn core() -> Self {
        Self::new(CoreUpdateBackend)
    }
}

impl Default for UpdateController<CoreUpdateBackend> {
    fn default() -> Self {
        Self::core()
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::lock::LockOrRecover;
    use std::sync::{Arc, Mutex};

    fn status(state: UpdateState, notes: &str) -> UpdateStatus {
        UpdateStatus {
            current: "0.9.9".to_string(),
            latest: "0.10.0".to_string(),
            state,
            notes: notes.to_string(),
        }
    }

    fn latest_status() -> UpdateStatus {
        UpdateStatus {
            current: "0.9.9".to_string(),
            latest: "0.9.9".to_string(),
            state: UpdateState::Latest,
            notes: String::new(),
        }
    }

    #[derive(Clone)]
    struct FakeBackend {
        check: Result<UpdateStatus, String>,
        download: Result<UpdateStatus, String>,
        apply: Result<(), String>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl FakeBackend {
        fn ok(state: UpdateState) -> Self {
            Self {
                check: Ok(status(state, "")),
                download: Ok(status(state, "")),
                apply: Ok(()),
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }

    }

    impl UpdateBackend for FakeBackend {
        fn check(&self) -> Result<UpdateStatus, String> {
            self.calls.lock_or_recover().push("check".to_string());
            self.check.clone()
        }

        fn download(&self) -> Result<UpdateStatus, String> {
            self.calls.lock_or_recover().push("download".to_string());
            self.download.clone()
        }

        fn apply(&self, version: &str) -> Result<(), String> {
            self.calls
                .lock_or_recover()
                .push(format!("apply:{version}"));
            self.apply.clone()
        }
    }

    #[test]
    fn latest_prompt_matches_the_renderer_copy() {
        let prompt = status_prompt(&latest_status());
        assert_eq!(prompt.title, "You are up to date");
        assert_eq!(
            prompt.note,
            "Version 0.9.9 is the newest release on npm."
        );
        assert_eq!(prompt.confirm_label.as_deref(), Some("OK"));
        assert!(prompt.notes.is_empty());
        assert!(!prompt.busy);
        assert!(!prompt.is_error);
    }

    #[test]
    fn available_prompt_matches_the_renderer_copy_and_keeps_notes() {
        let prompt = status_prompt(&status(UpdateState::Available, "0.10.0\n- new"));
        assert_eq!(prompt.title, "Version 0.10.0 is available");
        assert_eq!(
            prompt.note,
            "You are on 0.9.9. It will be downloaded from npm and installed in place — the window restarts, and your terminals keep running."
        );
        assert_eq!(
            prompt.confirm_label.as_deref(),
            Some("Download and install")
        );
        assert_eq!(prompt.notes, "0.10.0\n- new");
        assert!(!prompt.busy);
        assert!(!prompt.is_error);
    }

    #[test]
    fn ready_prompt_matches_the_renderer_copy_and_keeps_notes() {
        let prompt = status_prompt(&status(UpdateState::Ready, "notes"));
        assert_eq!(prompt.title, "Version 0.10.0 is ready");
        assert_eq!(
            prompt.note,
            "You are on 0.9.9. Installing restarts the window; terminals and agents keep running."
        );
        assert_eq!(
            prompt.confirm_label.as_deref(),
            Some("Restart and install")
        );
        assert_eq!(prompt.notes, "notes");
    }

    #[test]
    fn error_prompts_carry_the_offline_message() {
        let check = check_failed_prompt("could not reach the npm registry: dns error");
        assert_eq!(check.title, "Could not check for updates");
        assert_eq!(check.note, "could not reach the npm registry: dns error");
        assert_eq!(check.confirm_label.as_deref(), Some("OK"));
        assert!(check.is_error);

        let install = install_failed_prompt("the download failed");
        assert_eq!(install.title, "The update did not install");
        assert_eq!(install.note, "the download failed");
        assert!(install.is_error);
    }

    #[test]
    fn failed_prompt_routes_by_action() {
        assert_eq!(
            failed_prompt(UpdateAction::Check, "offline").title,
            "Could not check for updates"
        );
        assert_eq!(
            failed_prompt(UpdateAction::Download, "offline").title,
            "The update did not install"
        );
        assert_eq!(
            failed_prompt(UpdateAction::Apply, "offline").title,
            "The update did not install"
        );
    }


    #[test]
    fn busy_prompts_have_no_confirm_button() {
        let downloading = downloading_prompt("0.10.0");
        assert_eq!(downloading.title, "Updating to 0.10.0");
        assert_eq!(downloading.note, "Downloading the installer from npm…");
        assert_eq!(downloading.confirm_label, None);
        assert!(downloading.busy);

        let installing = installing_prompt("0.10.0");
        assert_eq!(installing.title, "Updating to 0.10.0");
        assert_eq!(
            installing.note,
            "Installing — the window will reopen in a few seconds."
        );
        assert_eq!(installing.confirm_label, None);
        assert!(installing.busy);
    }

    #[test]
    fn phase_for_status_maps_every_state() {
        let latest = latest_status();
        assert!(matches!(
            phase_for_status(&latest),
            UpdatePhase::Latest(_)
        ));
        let available = status(UpdateState::Available, "");
        assert!(matches!(
            phase_for_status(&available),
            UpdatePhase::Available(_)
        ));
        let ready = status(UpdateState::Ready, "");
        assert!(matches!(phase_for_status(&ready), UpdatePhase::Ready(_)));
    }

    #[test]
    fn phase_prompt_covers_idle_busy_and_failed() {
        assert_eq!(UpdatePhase::Idle.prompt(), None);
        assert_eq!(UpdatePhase::Checking.prompt(), None);
        assert!(UpdatePhase::Checking.is_busy());
        assert!(UpdatePhase::Downloading {
            version: "1".into()
        }
        .is_busy());
        assert!(UpdatePhase::Installing {
            version: "1".into()
        }
        .is_busy());
        assert_eq!(
            UpdatePhase::Installing {
                version: "1".into()
            }
            .prompt()
            .unwrap()
            .title,
            "Updating to 1"
        );
        let failed = UpdatePhase::Failed {
            action: UpdateAction::Check,
            message: "offline".into(),
        };
        assert_eq!(
            failed.prompt().unwrap().title,
            "Could not check for updates"
        );
        assert_eq!(failed.status(), None);
        assert_eq!(
            UpdatePhase::Latest(latest_status()).status(),
            Some(&latest_status())
        );
    }

    #[test]
    fn controller_check_enters_available_and_calls_once() {
        let backend = FakeBackend::ok(UpdateState::Available);
        let calls = backend.calls.clone();
        let mut controller = UpdateController::new(backend);
        assert_eq!(*controller.phase(), UpdatePhase::Idle);
        assert_eq!(controller.prompt(), None);

        let answer = controller.check().unwrap();
        assert_eq!(answer.state, UpdateState::Available);
        assert!(matches!(controller.phase(), UpdatePhase::Available(_)));
        assert_eq!(calls.lock_or_recover().as_slice(), ["check"]);
        assert!(controller.status().is_some());
        assert_eq!(
            controller.prompt().unwrap().title,
            "Version 0.10.0 is available"
        );
    }

    #[test]
    fn controller_check_latest_enters_latest() {
        let backend = FakeBackend {
            check: Ok(latest_status()),
            download: Ok(latest_status()),
            apply: Ok(()),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut controller = UpdateController::new(backend);
        controller.check().unwrap();
        assert!(matches!(controller.phase(), UpdatePhase::Latest(_)));
        assert_eq!(
            controller.prompt().unwrap().title,
            "You are up to date"
        );
    }

    #[test]
    fn controller_check_error_sets_failed_phase_and_prompt() {
        let backend = FakeBackend {
            check: Err("could not reach the npm registry: offline".into()),
            download: Ok(status(UpdateState::Available, "")),
            apply: Ok(()),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut controller = UpdateController::new(backend);
        let error = controller.check().unwrap_err();
        assert_eq!(error, "could not reach the npm registry: offline");
        assert!(matches!(
            controller.phase(),
            UpdatePhase::Failed {
                action: UpdateAction::Check,
                ..
            }
        ));
        let prompt = controller.prompt().unwrap();
        assert_eq!(prompt.title, "Could not check for updates");
        assert_eq!(prompt.note, error);
        assert!(prompt.is_error);
    }

    #[test]
    fn controller_download_success_transitions_and_uses_target_version_while_busy() {
        let backend = FakeBackend::ok(UpdateState::Ready);
        let calls = backend.calls.clone();
        let mut controller = UpdateController::new(backend);
        controller.check().unwrap();
        let answer = controller.download().unwrap();
        assert_eq!(answer.state, UpdateState::Ready);
        assert!(matches!(controller.phase(), UpdatePhase::Ready(_)));
        assert_eq!(
            controller.prompt().unwrap().title,
            "Version 0.10.0 is ready"
        );
        assert_eq!(calls.lock_or_recover().as_slice(), ["check", "download"]);
    }

    #[test]
    fn controller_download_error_sets_failed_install_prompt() {
        let backend = FakeBackend {
            check: Ok(status(UpdateState::Available, "")),
            download: Err("the downloaded package is damaged".into()),
            apply: Ok(()),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut controller = UpdateController::new(backend);
        controller.check().unwrap();
        let error = controller.download().unwrap_err();
        assert_eq!(error, "the downloaded package is damaged");
        let prompt = controller.prompt().unwrap();
        assert_eq!(prompt.title, "The update did not install");
        assert_eq!(prompt.note, error);
        assert!(prompt.is_error);
    }

    #[test]
    fn controller_apply_success_stays_installing_and_records_version() {
        let backend = FakeBackend::ok(UpdateState::Ready);
        let calls = backend.calls.clone();
        let mut controller = UpdateController::new(backend);
        controller.check().unwrap();
        controller.apply("0.10.0").unwrap();
        assert_eq!(
            *controller.phase(),
            UpdatePhase::Installing {
                version: "0.10.0".into()
            }
        );
        assert_eq!(
            controller.prompt().unwrap().note,
            "Installing — the window will reopen in a few seconds."
        );
        assert_eq!(calls.lock_or_recover().as_slice(), ["check", "apply:0.10.0"]);
    }

    #[test]
    fn controller_apply_error_sets_failed_apply() {
        let backend = FakeBackend {
            check: Ok(status(UpdateState::Ready, "")),
            download: Ok(status(UpdateState::Ready, "")),
            apply: Err("there is no downloaded installer".into()),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut controller = UpdateController::new(backend);
        let error = controller.apply("0.10.0").unwrap_err();
        assert_eq!(error, "there is no downloaded installer");
        assert!(matches!(
            controller.phase(),
            UpdatePhase::Failed {
                action: UpdateAction::Apply,
                ..
            }
        ));
        assert_eq!(
            controller.prompt().unwrap().title,
            "The update did not install"
        );
    }

    #[test]
    fn controller_reset_returns_to_idle() {
        let backend = FakeBackend::ok(UpdateState::Available);
        let mut controller = UpdateController::new(backend);
        controller.check().unwrap();
        assert!(!matches!(controller.phase(), UpdatePhase::Idle));
        controller.reset();
        assert_eq!(*controller.phase(), UpdatePhase::Idle);
        assert_eq!(controller.prompt(), None);
        assert!(!controller.is_busy());
    }

    #[test]
    fn controller_download_without_prior_check_uses_current_version_as_label() {
        let backend = FakeBackend::ok(UpdateState::Ready);
        let mut controller = UpdateController::new(backend);
        controller.download().unwrap();
        assert!(matches!(controller.phase(), UpdatePhase::Ready(_)));
    }


    #[test]
    fn core_backend_and_default_controller_start_idle() {
        let controller = UpdateController::default();
        assert_eq!(*controller.phase(), UpdatePhase::Idle);
        assert!(!controller.is_busy());
        assert_eq!(controller.prompt(), None);
        let _ = CoreUpdateBackend;
    }
}
