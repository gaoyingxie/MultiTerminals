//! Update-check integration built on `mt_gpui_shell::update`.
//!
//! `UpdateController<CoreUpdateBackend>` runs on a background worker thread (the
//! UI never blocks on the network). The pure functions here translate commands
//! into controller calls and turn the resulting `UpdatePhase` into English
//! status text, prompt buttons and retry actions that the Settings panel renders.

pub use mt_gpui_shell::update::{
    current_version, status_prompt, UpdateAction, UpdateBackend, UpdateController, UpdatePhase,
    UpdatePrompt, UpdateState, UpdateStatus,
};

/// A request queued to the background update worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCommand {
    Check,
    /// Download the newer package and hand it to the installer.
    DownloadAndInstall,
    Apply(String),
}

/// Execute one command against a controller. Returns the resulting phase.
/// Errors are carried by the phase (`Failed { action, message }`) exactly as
/// the shell controller defines them.
pub fn run_update_command<B: UpdateBackend>(
    controller: &mut UpdateController<B>,
    command: &UpdateCommand,
) -> UpdatePhase {
    match command {
        UpdateCommand::Check => {
            let _ = controller.check();
        }
        UpdateCommand::DownloadAndInstall => {
            match controller.download() {
                Ok(status) if status.state == UpdateState::Ready => {
                    let _ = controller.apply(&status.latest);
                }
                Ok(_) | Err(_) => {}
            }
        }
        UpdateCommand::Apply(version) => {
            let _ = controller.apply(version);
        }
    }
    controller.phase().clone()
}

/// The button that confirms the prompt for this phase, with the command it
/// queues. `Latest` / error prompts confirm with a dismiss (no command).
pub fn confirm_command(phase: &UpdatePhase) -> Option<(String, Option<UpdateCommand>)> {
    match phase {
        UpdatePhase::Available(_) => Some((
            "Download and install".to_string(),
            Some(UpdateCommand::DownloadAndInstall),
        )),
        UpdatePhase::Ready(status) => Some((
            "Restart and install".to_string(),
            Some(UpdateCommand::Apply(status.latest.clone())),
        )),
        UpdatePhase::Latest(_) => Some(("OK".to_string(), None)),
        UpdatePhase::Failed { .. } => None,
        UpdatePhase::Idle
        | UpdatePhase::Checking
        | UpdatePhase::Downloading { .. }
        | UpdatePhase::Installing { .. } => None,
    }
}

/// Retry button for a failed phase: re-run the step that failed (an apply
/// failure re-checks so the next Ready status can be retried with a version).
pub fn retry_command(phase: &UpdatePhase) -> Option<UpdateCommand> {
    match phase {
        UpdatePhase::Failed {
            action: UpdateAction::Check,
            ..
        } => Some(UpdateCommand::Check),
        UpdatePhase::Failed {
            action: UpdateAction::Download,
            ..
        } => Some(UpdateCommand::DownloadAndInstall),
        UpdatePhase::Failed {
            action: UpdateAction::Apply,
            ..
        } => Some(UpdateCommand::Check),
        _ => None,
    }
}

/// Is this failure the "cargo build output is not an installed copy" case?
pub fn is_not_installed_error(message: &str) -> bool {
    message.contains("not installed by the setup package")
        || message.contains("install the new version from npm")
        || message.contains("no uninstall.exe")
}

/// Short status-line text for the current phase.
pub fn phase_status_line(phase: &UpdatePhase) -> String {
    match phase {
        UpdatePhase::Idle => format!("Version {}", current_version()),
        UpdatePhase::Checking => "Checking for updates...".to_string(),
        UpdatePhase::Latest(status) => format!("Up to date (version {})", status.current),
        UpdatePhase::Available(status) => format!("Version {} is available", status.latest),
        UpdatePhase::Ready(status) => {
            format!("Version {} is ready — restart and install", status.latest)
        }
        UpdatePhase::Downloading { version } => format!("Downloading {version}..."),
        UpdatePhase::Installing { version } => {
            format!("Installing {version} — restarting...")
        }
        UpdatePhase::Failed { message, .. } => {
            if is_not_installed_error(message) {
                format!("Not installed: {message}")
            } else {
                format!("Update failed: {message}")
            }
        }
    }
}

/// Prompt shown in the Settings panel / modal for this phase, if any.
pub fn prompt_for(phase: &UpdatePhase) -> Option<UpdatePrompt> {
    phase.prompt()
}

/// Version readout for the Settings panel.
pub fn version_label() -> String {
    format!("Version {}", current_version())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_gpui_shell::update::{check_failed_prompt, install_failed_prompt};
    use std::sync::{Arc, Mutex};

    fn status(state: UpdateState) -> UpdateStatus {
        UpdateStatus {
            current: "0.9.9".to_string(),
            latest: "0.10.0".to_string(),
            state,
            notes: "release notes".to_string(),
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
        fn ok(check: UpdateState, download: UpdateState) -> Self {
            Self {
                check: Ok(status(check)),
                download: Ok(status(download)),
                apply: Ok(()),
                calls: Arc::new(Mutex::new(Vec::new())),
            }
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl UpdateBackend for FakeBackend {
        fn check(&self) -> Result<UpdateStatus, String> {
            self.calls.lock().unwrap().push("check".into());
            self.check.clone()
        }
        fn download(&self) -> Result<UpdateStatus, String> {
            self.calls.lock().unwrap().push("download".into());
            self.download.clone()
        }
        fn apply(&self, version: &str) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("apply:{version}"));
            self.apply.clone()
        }
    }

    #[test]
    fn check_available_enters_available_phase_and_prompt() {
        let backend = FakeBackend::ok(UpdateState::Available, UpdateState::Ready);
        let mut controller = UpdateController::new(backend.clone());
        let phase = run_update_command(&mut controller, &UpdateCommand::Check);
        assert!(matches!(phase, UpdatePhase::Available(_)));
        let prompt = prompt_for(&phase).unwrap();
        assert_eq!(prompt.title, "Version 0.10.0 is available");
        assert_eq!(prompt.confirm_label.as_deref(), Some("Download and install"));
        assert_eq!(prompt.notes, "release notes");
        assert_eq!(backend.calls(), vec!["check"]);
    }

    #[test]
    fn check_latest_enters_latest_with_ok_confirm() {
        let backend = FakeBackend {
            check: Ok(latest_status()),
            download: Ok(latest_status()),
            apply: Ok(()),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut controller = UpdateController::new(backend);
        let phase = run_update_command(&mut controller, &UpdateCommand::Check);
        assert!(matches!(phase, UpdatePhase::Latest(_)));
        assert_eq!(confirm_command(&phase), Some(("OK".to_string(), None)));
        assert_eq!(prompt_for(&phase).unwrap().title, "You are up to date");
    }

    #[test]
    fn download_and_install_runs_through_apply() {
        let backend = FakeBackend::ok(UpdateState::Available, UpdateState::Ready);
        let mut controller = UpdateController::new(backend.clone());
        let phase = run_update_command(&mut controller, &UpdateCommand::DownloadAndInstall);
        assert_eq!(
            phase,
            UpdatePhase::Installing {
                version: "0.10.0".to_string()
            }
        );
        assert_eq!(backend.calls(), vec!["download", "apply:0.10.0"]);
        let prompt = prompt_for(&phase).unwrap();
        assert!(prompt.busy);
        assert_eq!(
            prompt.note,
            "Installing — the window will reopen in a few seconds."
        );
    }

    #[test]
    fn download_success_without_apply_is_reported_as_ready() {
        // If the backend answered Available (not Ready) there is nothing staged;
        // no apply call should happen and the phase stays actionable.
        let backend = FakeBackend::ok(UpdateState::Available, UpdateState::Available);
        let mut controller = UpdateController::new(backend.clone());
        let phase = run_update_command(&mut controller, &UpdateCommand::DownloadAndInstall);
        assert!(matches!(phase, UpdatePhase::Available(_)));
        assert_eq!(backend.calls(), vec!["download"]);
    }

    #[test]
    fn apply_command_reports_installing_on_success() {
        let backend = FakeBackend::ok(UpdateState::Ready, UpdateState::Ready);
        let mut controller = UpdateController::new(backend.clone());
        let phase = run_update_command(&mut controller, &UpdateCommand::Apply("0.10.0".into()));
        assert!(matches!(phase, UpdatePhase::Installing { .. }));
        assert_eq!(backend.calls(), vec!["apply:0.10.0"]);
    }

    #[test]
    fn check_error_sets_failed_phase_with_retry() {
        let backend = FakeBackend {
            check: Err("could not reach the npm registry: dns error".into()),
            download: Ok(status(UpdateState::Ready)),
            apply: Ok(()),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut controller = UpdateController::new(backend);
        let phase = run_update_command(&mut controller, &UpdateCommand::Check);
        assert!(matches!(
            phase,
            UpdatePhase::Failed {
                action: UpdateAction::Check,
                ..
            }
        ));
        let prompt = prompt_for(&phase).unwrap();
        assert!(prompt.is_error);
        assert_eq!(prompt.title, "Could not check for updates");
        assert_eq!(retry_command(&phase), Some(UpdateCommand::Check));
        assert!(phase_status_line(&phase).contains("Update failed"));
    }

    #[test]
    fn download_error_sets_failed_download_with_retry() {
        let backend = FakeBackend {
            check: Ok(status(UpdateState::Available)),
            download: Err("the downloaded package is damaged".into()),
            apply: Ok(()),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut controller = UpdateController::new(backend.clone());
        let phase = run_update_command(&mut controller, &UpdateCommand::DownloadAndInstall);
        assert!(matches!(
            phase,
            UpdatePhase::Failed {
                action: UpdateAction::Download,
                ..
            }
        ));
        assert_eq!(prompt_for(&phase).unwrap().title, "The update did not install");
        assert_eq!(
            retry_command(&phase),
            Some(UpdateCommand::DownloadAndInstall)
        );
        assert_eq!(backend.calls(), vec!["download"]);
    }

    #[test]
    fn apply_error_sets_failed_apply_and_marks_not_installed() {
        let backend = FakeBackend {
            check: Ok(status(UpdateState::Ready)),
            download: Ok(status(UpdateState::Ready)),
            apply: Err("this copy was not installed by the setup package (no uninstall.exe in C:\\dev), so it will not replace itself -- install the new version from npm instead".into()),
            calls: Arc::new(Mutex::new(Vec::new())),
        };
        let mut controller = UpdateController::new(backend);
        let phase = run_update_command(&mut controller, &UpdateCommand::Apply("0.10.0".into()));
        assert!(matches!(
            phase,
            UpdatePhase::Failed {
                action: UpdateAction::Apply,
                ..
            }
        ));
        let line = phase_status_line(&phase);
        assert!(line.starts_with("Not installed:"), "{line}");
        assert_eq!(retry_command(&phase), Some(UpdateCommand::Check));
        assert!(prompt_for(&phase).unwrap().is_error);
    }

    #[test]
    fn confirm_command_labels_cover_available_ready_and_dismiss() {
        let available = status(UpdateState::Available);
        let phase = UpdatePhase::Available(available.clone());
        assert_eq!(
            confirm_command(&phase),
            Some((
                "Download and install".to_string(),
                Some(UpdateCommand::DownloadAndInstall)
            ))
        );
        let ready = UpdatePhase::Ready(status(UpdateState::Ready));
        assert_eq!(
            confirm_command(&ready),
            Some((
                "Restart and install".to_string(),
                Some(UpdateCommand::Apply("0.10.0".to_string()))
            ))
        );
        let latest = UpdatePhase::Latest(latest_status());
        assert_eq!(confirm_command(&latest), Some(("OK".to_string(), None)));
        let failed = UpdatePhase::Failed {
            action: UpdateAction::Check,
            message: "offline".into(),
        };
        assert_eq!(confirm_command(&failed), None);
        assert_eq!(retry_command(&failed), Some(UpdateCommand::Check));
        assert_eq!(confirm_command(&UpdatePhase::Idle), None);
        assert_eq!(retry_command(&UpdatePhase::Idle), None);
    }

    #[test]
    fn busy_phases_show_busy_prompts_and_installing_text_mentions_restart() {
        let downloading = UpdatePhase::Downloading {
            version: "0.10.0".into(),
        };
        assert!(prompt_for(&downloading).unwrap().busy);
        assert_eq!(
            phase_status_line(&downloading),
            "Downloading 0.10.0..."
        );
        let installing = UpdatePhase::Installing {
            version: "0.10.0".into(),
        };
        assert!(phase_status_line(&installing).contains("restart"));
        assert!(prompt_for(&installing).unwrap().busy);
        assert!(prompt_for(&UpdatePhase::Idle).is_none());
        assert!(prompt_for(&UpdatePhase::Checking).is_none());
    }

    #[test]
    fn status_text_for_latest_and_available_and_version_label() {
        let latest = UpdatePhase::Latest(latest_status());
        assert_eq!(phase_status_line(&latest), "Up to date (version 0.9.9)");
        let available = UpdatePhase::Available(status(UpdateState::Available));
        assert_eq!(
            phase_status_line(&available),
            "Version 0.10.0 is available"
        );
        assert!(version_label().starts_with("Version "));
        assert!(!current_version().is_empty());
    }

    #[test]
    fn not_installed_error_detection() {
        assert!(is_not_installed_error(
            "this copy was not installed by the setup package (no uninstall.exe in C:\\x)"
        ));
        assert!(is_not_installed_error(
            "install the new version from npm instead"
        ));
        assert!(!is_not_installed_error("could not reach the npm registry"));
        assert!(!is_not_installed_error("the download failed"));
    }

    #[test]
    fn shell_prompt_helpers_remain_the_copy_source() {
        // Sanity check that our prompt strings come from the shell crate.
        assert_eq!(
            check_failed_prompt("x").title,
            prompt_for(&UpdatePhase::Failed {
                action: UpdateAction::Check,
                message: "x".into()
            })
            .unwrap()
            .title
        );
        assert_eq!(
            install_failed_prompt("x").title,
            prompt_for(&UpdatePhase::Failed {
                action: UpdateAction::Download,
                message: "x".into()
            })
            .unwrap()
            .title
        );
        assert_eq!(status_prompt(&latest_status()).title, "You are up to date");
    }
}
