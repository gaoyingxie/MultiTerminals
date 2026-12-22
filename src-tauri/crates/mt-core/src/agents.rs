//! The agent CLIs the `+` menu can start — ported from the Electron main process at
//! the Tauri cutover.
//!
//! A short fixed list on purpose: "is it installed?" is answered by looking for a
//! known name on PATH, which is a question with a trustworthy answer. Scanning for
//! anything that looks like an agent is not — and a menu row that spawns a typo is
//! worse than no row at all.
//!
//! Primary names only. `claude` is a real .exe on this machine, while `codex` and
//! `pi` are npm shims (`codex.cmd`, `pi.cmd`); none is spawned directly (the agent
//! runs through the user's own shell, see `PtyCreateRequest.command`), so all work
//! the same way.

use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use crate::types::AgentOption;
use crate::which::which;
use serde::Serialize;

/// What the identity strip can say about an installed agent without guessing:
/// the version its CLI prints and, when the CLI exposes it, the account method.
#[derive(Serialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatus {
    pub version: String,
    /// Subscription tier when the CLI reports one (`subscriptionType`).
    pub plan: Option<String>,
    /// How the account is authenticated; this is not a plan, but it is the
    /// only account fact Claude exposes on installs without a subscription —
    /// and the only one Codex's CLI prints at all.
    pub account: Option<String>,
    /// Whether the CLI says an account is signed in. Only Codex answers this
    /// (`codex login status`); absent means "was not asked", never "signed out".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logged_in: Option<bool>,
    /// How that account signs in, in the CLI's own words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
}

/// A probe must not flash a console window on the user's screen.
///
/// `--version` and `auth status` are run once per chat tab; without this the
/// spawn raises a black window for a fraction of a second each time.
#[cfg(windows)]
fn hide_console(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_cmd: &mut std::process::Command) {}

/// `command arg…`, run the way every probe here runs: no console window, no input.
///
/// Through `cmd` on Windows because that is what resolves an npm shim (`codex.cmd`,
/// `pi.cmd`) — `Command::new` looks for an `.exe` only.
fn probe_command(command: &str, args: &[&str]) -> Command {
    let mut cmd = if cfg!(windows) {
        let mut cmd = Command::new("cmd");
        cmd.args(["/D", "/S", "/C", &format!("{command} {}", args.join(" "))]);
        cmd
    } else {
        let mut cmd = Command::new(command);
        cmd.args(args);
        cmd
    };
    let target = which(command).unwrap_or_else(|| command.to_string());
    crate::chat_process::apply_path_budget_to_command(&mut cmd, Some(&target));
    hide_console(&mut cmd);
    cmd.stdin(Stdio::null());
    cmd
}

fn run_version(command: &str, arg: &str) -> String {
    let Ok(output) = probe_command(command, &[arg]).stderr(Stdio::null()).output() else {
        return String::new();
    };
    if !output.status.success() {
        return String::new();
    }
    version_token(&String::from_utf8_lossy(&output.stdout))
}

/// The version in what `--version` printed.
///
/// "2.1.322 (Claude Code)" and "1.5.2" lead with the number; Codex leads with its own
/// name ("codex-cli 0.154.0"), and a first word without a digit in it is not a version.
fn version_token(text: &str) -> String {
    let has_digit = |word: &str| word.bytes().any(|byte| byte.is_ascii_digit());
    let mut words = text.split_whitespace();
    let first = words.next().unwrap_or("");
    match words.next() {
        Some(second) if !has_digit(first) && has_digit(second) => second.to_string(),
        _ => first.to_string(),
    }
}

/// `plan` is what Claude's own auth status reports (subscription type when
/// present, otherwise the auth method). Codex reports its sign-in and nothing of
/// a plan; Pi has no account concept, so it is None.
pub fn status(command: &str) -> AgentStatus {
    if !is_known_agent_command(command) {
        return AgentStatus::default();
    }
    let mut status = AgentStatus {
        version: run_version(command, "--version"),
        ..AgentStatus::default()
    };
    match command {
        "claude" => (status.plan, status.account) = run_auth_details(command),
        "codex" => {
            let (logged_in, auth_method) =
                codex_login(&run_login_status(command).unwrap_or_default());
            status.logged_in = logged_in;
            // The same fact the strip already shows for Claude: how the account
            // authenticates, where there is no plan to show instead.
            status.account.clone_from(&auth_method);
            status.auth_method = auth_method;
        }
        _ => {}
    }
    status
}

/// How long `codex login status` may take. It reads one file and exits; the bound is
/// for a broken install, whose probe must not hold the identity strip hostage.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5);

/// What `codex login status` prints, on either stream.
///
/// Codex writes the answer to **stderr** and exits 1 when signed out, so neither
/// "stdout only" nor "success only" — the two rules the other probes use — would see it.
fn run_login_status(command: &str) -> Option<String> {
    let child = probe_command(command, &["login", "status"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    // Killing `cmd` alone leaves the `node` under it running, so a probe that is
    // given up on takes its whole tree: the job ends it when this returns.
    let _job = crate::job::join(child.id());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let output = rx.recv_timeout(LOGIN_TIMEOUT).ok()?.ok()?;
    Some(format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}

/// The sign-in state in what `codex login status` printed.
///
/// An API key is printed next to its method, masked ("Logged in using an API key -
/// sk-…-ABCD"); only the method is kept, so nothing key-shaped can reach the strip.
fn codex_login(text: &str) -> (Option<bool>, Option<String>) {
    for line in text.lines().map(str::trim) {
        if line.starts_with("Not logged in") {
            return (Some(false), None);
        }
        let Some(method) = line.strip_prefix("Logged in using ") else {
            continue;
        };
        let method = method.split(" - ").next().unwrap_or("").trim();
        let method = if method.to_ascii_lowercase().contains("api key") {
            "API key"
        } else {
            method
        };
        return (Some(true), Some(method.to_string()));
    }
    (None, None)
}

fn auth_details(value: &serde_json::Value) -> (Option<String>, Option<String>) {
    let plan = ["subscriptionType", "plan"]
        .iter()
        .find_map(|key| value.get(*key).and_then(|v| v.as_str()))
        .map(str::to_string);
    let account = value.get("authMethod").and_then(|v| v.as_str()).map(|found| {
        match found {
            "oauth_token" => "OAuth".to_string(),
            "api_key" => "API key".to_string(),
            other => other.to_string(),
        }
    });
    (plan, account)
}

fn run_auth_details(command: &str) -> (Option<String>, Option<String>) {
    let output = probe_command(command, &["auth", "status"])
        .stderr(Stdio::null())
        .output();
    let Ok(output) = output else { return (None, None) };
    if !output.status.success() {
        return (None, None);
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return (None, None);
    };
    auth_details(&value)
}


const CANDIDATES: [(&str, &str); 3] = [("claude", "Claude"), ("codex", "Codex"), ("pi", "Pi")];

/// Every agent installed here, in menu order.
///
/// Resolution goes through `which.rs`, the same PATH scan (plus `where.exe`
/// fallback) the shell picker uses — an app launched from the Start Menu does not
/// inherit a dev shell's PATH, so "is claude installed" has to be asked the careful
/// way or the menu silently loses its main entry point.
pub fn list_agents() -> Vec<AgentOption> {
    CANDIDATES
        .iter()
        .filter(|(command, _)| which(command).is_some())
        .map(|(command, label)| AgentOption {
            command: (*command).to_string(),
            label: (*label).to_string(),
        })
        .collect()
}

/// True for a command the `+` menu itself offered.
///
/// Main is the last gate before a string reaches a pty, and "type this into the
/// user's shell" is exactly the kind of field that must not be taken on trust from
/// a renderer, however small the surface is. The renderer only ever sends values it
/// got from `list_agents()`, so an allowlist costs nothing.
///
/// Both callers exist: `write_handoff` and `pty_create` gate on it in
/// `commands.rs`.
pub fn is_known_agent_command(command: &str) -> bool {
    CANDIDATES.iter().any(|(c, _)| *c == command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_subscription_plan_leads_the_account() {
        let (plan, account) = auth_details(&json!({
            "subscriptionType": "max",
            "authMethod": "oauth_token"
        }));
        assert_eq!(plan.as_deref(), Some("max"));
        assert_eq!(account.as_deref(), Some("OAuth"));
    }

    #[test]
    fn no_plan_still_reports_how_the_account_authenticates() {
        let (plan, account) = auth_details(&json!({ "authMethod": "api_key" }));
        assert_eq!(plan, None);
        assert_eq!(account.as_deref(), Some("API key"));
    }

    #[test]
    fn a_version_is_the_number_a_cli_prints() {
        // Codex puts its own name first.
        assert_eq!(version_token("codex-cli 0.154.0\n"), "0.154.0");
        assert_eq!(version_token("2.1.3 (Claude Code)"), "2.1.3");
        assert_eq!(version_token("0.9.1"), "0.9.1");
        assert_eq!(version_token("codex-cli"), "codex-cli");
        assert_eq!(version_token("  "), "");
    }

    #[test]
    fn codex_says_whether_it_is_signed_in_and_how() {
        let signed_in = |text: &str| codex_login(text);
        assert_eq!(
            signed_in("\nLogged in using ChatGPT\n"),
            (Some(true), Some("ChatGPT".to_string()))
        );
        // The masked key on the same line never leaves the parser.
        assert_eq!(
            signed_in("Logged in using an API key - sk-proj-***WXYZ"),
            (Some(true), Some("API key".to_string()))
        );
        assert_eq!(
            signed_in("Logged in using API key"),
            (Some(true), Some("API key".to_string()))
        );
        assert_eq!(signed_in("Not logged in"), (Some(false), None));
        // An update notice, an error, a version of Codex that says something else:
        // not a claim either way.
        assert_eq!(signed_in("codex: something went wrong"), (None, None));
        assert_eq!(signed_in(""), (None, None));
    }
}
