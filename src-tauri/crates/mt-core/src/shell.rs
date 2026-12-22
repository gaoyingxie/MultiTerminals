//! Finding the shells on this machine and the args that start them — ported from
//! the Electron main process at the Tauri cutover.
//!
//! Windows only, and deliberately so: the app is Windows-only end to end (NSIS,
//! ConPTY, `taskkill`, PowerShell/WMI probes), and `docs/tauri-migration.md` §13
//! records that as an accepted assumption rather than a gap. The TypeScript this
//! replaces carried a POSIX branch that nothing could reach.

use std::path::{Path, PathBuf};

use crate::types::ShellOption;
use crate::which::{
    first_existing, local_app_data, preferred_source, program_files, program_files_x86, which,
};

/// The directories Git for Windows exposes `git.exe` from, relative to its root.
///
/// All three ship one, and which one PATH answers with depends on the install —
/// the installer puts `<Git>\cmd` on PATH, but tools that add `<Git>\mingw64\bin`
/// exist, and on this machine that is the one `which` finds first.
const GIT_BIN_DIRS: [&str; 3] = ["cmd", "bin", "mingw64"];

/// Where Git for Windows keeps `bash.exe`, given that `git.exe` was found.
///
/// This is the whole reason the "installer locations" side exists. The Git
/// installer adds `<Git>\cmd` to PATH — that directory has `git.exe` but NOT
/// `bash.exe`, which lives in `<Git>\bin`. So `where bash.exe` fails on a machine
/// that plainly has Git Bash installed (measured on this machine: `where bash.exe`
/// → not found, while `C:\Program Files\Git\bin\bash.exe` exists).
///
/// `<Git>\bin\bash.exe` is preferred over `<Git>\usr\bin\bash.exe`: the former is
/// the wrapper that sets up the MSYS environment the way the Git Bash shortcut
/// does. That preference is ALSO why the shell list asks for these paths before it
/// asks PATH (`installer_first`): `<Git>\usr\bin` is on PATH on a machine where
/// some tool has put it there, so `where bash.exe` answers with the raw binary and
/// the wrapper is never reached.
///
/// The root is found by walking UP while the directory is one Git puts on PATH, not
/// by taking a fixed two levels: `<Git>\mingw64\bin\git.exe` is a real hit (this
/// machine's first one), and two levels up from it is `<Git>\mingw64` — every path
/// derived from there is one that cannot exist.
///
/// Public because "open this folder in Git Bash" (openers.rs) needs exactly this
/// answer: it is one piece of knowledge about where Git installs, and the menu it
/// feeds is the same one `list_shells()` feeds.
pub fn git_bash_paths() -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();

    // Derive it from the git that IS on PATH, so a non-standard install (scoop,
    // chocolatey, a portable unzip) works without being hard-coded here.
    if let Some(git) = which("git.exe").or_else(|| which("git")) {
        let mut root = PathBuf::from(&git);
        root.pop();
        while let Some(name) = root.file_name().and_then(|n| n.to_str()) {
            if !GIT_BIN_DIRS.contains(&name.to_lowercase().as_str()) {
                break;
            }
            root.pop();
        }
        if !root.as_os_str().is_empty() {
            paths.push(
                root.join("bin")
                    .join("bash.exe")
                    .to_string_lossy()
                    .into_owned(),
            );
            paths.push(
                root.join("usr")
                    .join("bin")
                    .join("bash.exe")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }

    let program_files = program_files();
    let program_files_x86 = program_files_x86();

    paths.push(
        program_files
            .join("Git")
            .join("bin")
            .join("bash.exe")
            .to_string_lossy()
            .into_owned(),
    );
    paths.push(
        program_files_x86
            .join("Git")
            .join("bin")
            .join("bash.exe")
            .to_string_lossy()
            .into_owned(),
    );
    if let Some(local_app_data) = local_app_data() {
        paths.push(
            local_app_data
                .join("Programs")
                .join("Git")
                .join("bin")
                .join("bash.exe")
                .to_string_lossy()
                .into_owned(),
        );
    }

    paths
}

/// A candidate shell, in order of preference.
struct Candidate {
    exe: &'static str,
    label: &'static str,
    /// Absolute fallbacks for an install that never puts the binary on PATH.
    well_known: Option<fn() -> Vec<String>>,
    /// Ask `well_known` BEFORE PATH, because PATH's answer is the wrong build of
    /// the same program. See `git_bash_paths`.
    installer_first: bool,
}

/// Candidates in order of preference. The first one found becomes the default.
fn windows_shells() -> Vec<Candidate> {
    vec![
        Candidate {
            exe: "pwsh.exe",
            label: "PowerShell 7",
            // MSI installs put pwsh here; only the Store build gets a WindowsApps
            // alias.
            well_known: Some(|| {
                vec![program_files()
                    .join("PowerShell")
                    .join("7")
                    .join("pwsh.exe")
                    .to_string_lossy()
                    .into_owned()]
            }),
            installer_first: false,
        },
        Candidate {
            exe: "powershell.exe",
            label: "Windows PowerShell",
            well_known: None,
            installer_first: false,
        },
        Candidate {
            exe: "bash.exe",
            label: "Git Bash",
            well_known: Some(git_bash_paths),
            installer_first: true,
        },
        Candidate {
            exe: "cmd.exe",
            label: "Command Prompt",
            well_known: None,
            installer_first: false,
        },
    ]
}

/// Every shell we can actually find on this machine, best first.
pub fn list_shells() -> Vec<ShellOption> {
    let mut found: Vec<ShellOption> = Vec::new();

    for candidate in windows_shells() {
        // PATH first (that is what a user's own `which` would say), then the
        // installer locations this binary is known to hide in — or the other way
        // round for a candidate where PATH answers with the wrong build.
        let exe = candidate.exe;
        let known = candidate.well_known;
        let resolved = preferred_source(
            || which(exe),
            || first_existing(&known.map(|f| f()).unwrap_or_default()),
            candidate.installer_first,
        );
        if let Some(path) = resolved {
            found.push(ShellOption {
                path,
                label: candidate.label.to_string(),
            });
        }
    }

    if found.is_empty() {
        if let Ok(fallback) = std::env::var("SHELL") {
            if !fallback.trim().is_empty() && Path::new(&fallback).exists() {
                let label = Path::new(&fallback)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| fallback.clone());
                found.push(ShellOption {
                    path: fallback,
                    label,
                });
            }
        }
    }

    found
}

/// The shell to use when the user has not picked one.
pub fn default_shell() -> String {
    let shells = list_shells();
    if let Some(first) = shells.first() {
        return first.path.clone();
    }
    // ComSpec is always set on Windows — this practically never fails.
    std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string())
}

/// Args that start a shell as a clean, interactive terminal.
///
/// We deliberately do not pass `-NoProfile`: the user's own profile is the point of
/// having their shell in here.
///
/// **This table is the only copy.** The phase 0 spike grew a second one that
/// passed `--login -i` to pwsh (the GIT BASH rule below), and the symptom was a
/// shell that started, printed a prompt and echoed keystrokes while every typed
/// command did nothing — which from the outside looks exactly like a framework
/// limitation. See `docs/tauri-migration-phase0.md`, pitfall 7.
pub fn shell_args(shell_path: &str) -> Vec<String> {
    let base = Path::new(shell_path)
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    match base.as_str() {
        // PowerShell 7 is UTF-8 native; nothing to configure.
        "pwsh.exe" | "pwsh" => vec!["-NoLogo".to_string()],
        // Windows PowerShell 5.1 reads and writes at the system ANSI code page, so
        // a command emitting raw UTF-8 (git, node, curl) comes back double-encoded.
        // -NoExit keeps the session interactive after the setup command runs.
        "powershell.exe" => vec![
            "-NoLogo".to_string(),
            "-NoExit".to_string(),
            "-Command".to_string(),
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8".to_string(),
        ],
        // Same problem: cmd writes at the OEM code page. /k keeps it interactive.
        "cmd.exe" => vec!["/k".to_string(), "chcp 65001>nul".to_string()],
        // Git Bash needs a login shell, otherwise PATH and the prompt are wrong.
        "bash.exe" | "bash" => vec!["--login".to_string(), "-i".to_string()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::shell_args;

    #[test]
    fn shell_args_follow_the_table() {
        assert_eq!(
            shell_args("C:\\Program Files\\PowerShell\\7\\pwsh.exe"),
            vec!["-NoLogo"]
        );
        assert_eq!(
            shell_args("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
            vec![
                "-NoLogo",
                "-NoExit",
                "-Command",
                "[Console]::OutputEncoding=[Text.Encoding]::UTF8"
            ]
        );
        assert_eq!(shell_args("cmd.exe"), vec!["/k", "chcp 65001>nul"]);
        assert_eq!(
            shell_args("C:\\Program Files\\Git\\bin\\bash.exe"),
            vec!["--login", "-i"]
        );
        // An unknown shell is started bare rather than given a guessed flag.
        assert!(shell_args("C:\\tools\\nu.exe").is_empty());
    }
}
