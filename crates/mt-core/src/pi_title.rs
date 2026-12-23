//! pi's window title, and the extension that makes it say what the tab is doing.
//!
//! pi publishes `π - <session name> - <folder>`, or `π - <folder>` when the session
//! has no name (`interactive-mode.js`, `updateTerminalTitle`). pi itself only sets a
//! name when the user runs `/name`; the name the tab is really known by — the one
//! pi's own resume screen shows — is the latest `session_info` name, else the FIRST
//! USER MESSAGE, and that never reaches the title. The extension also asks the
//! session's own model for a name on the first prompt, so the common case gets a
//! real title instead of the folder (see `pi-title.ts`). Without it, an unrenamed
//! pi tab told the app nothing but its folder, and six tabs in one folder all read
//! `MultiTerminals` (measured 2026-10-27).
//!
//! The app cannot work this out by itself: a session file (`~/.pi/agent/sessions/…`)
//! carries no pid, so with two pi tabs in one folder there is no honest way to say
//! which file belongs to which tab. pi *can* — it is running inside exactly one
//! session — so the fix is an extension of ours that republishes that session's own
//! title (one `-e <entry>`, see `pi_ext.rs`), and the app's existing OSC 0 parsing
//! draws it unchanged.
//!
//! # Where the files live
//!
//! The extension source rides inside the binary (`pi_ext.rs`) and is materialised on
//! demand in the app's own data directory — one artifact, no resource plumbing.
//! Nothing is written to the user's pi configuration: the flag rides on
//! the command line of the tabs this app starts, and a `pi` the user typed by hand
//! runs exactly as before.

use crate::handoff::is_quotable_path;
use crate::pi_ext;

/// The agent whose command line carries the flag. Only this one: the extension is
/// pi's API, and another agent handed `-e` would refuse to start.
const PI: &str = "pi";

/// The entry a terminal tab loads, once it is on disk and current.
///
/// `None` means the entry could not be written — a read-only profile, a policy — and
/// the tab keeps the plain command. That is the honest failure: a tab without the
/// title extension falls back to the folder name, whereas a tab pointed at a missing
/// file starts pi to an error.
fn tab_extension() -> Option<String> {
    pi_ext::tab_extension().map(|path| path.to_string_lossy().into_owned())
}

/// The line to type into a pi tab's shell, with our title extension loaded.
///
/// Every other command is returned untouched — including a line that merely *starts*
/// with the same letters (`ping`), which is why the agent name is compared whole.
pub fn with_extension(line: &str) -> String {
    if !is_pi_command(line) {
        return line.to_string();
    }
    compose(line, tab_extension())
}

/// Whether this composed line starts the pi CLI, and nothing else.
fn is_pi_command(line: &str) -> bool {
    match line.split_once(' ') {
        Some((agent, _)) => agent == PI,
        None => line == PI,
    }
}

/// The same line with `-e "<extension>"` inserted after the agent name.
///
/// The flag goes BEFORE any positional argument, because the one positional a
/// composed line can carry is a handoff document (`pi "Read <path> and continue."`)
/// — pi takes that as the initial prompt, and an argument order that depends on the
/// flag's position is not something worth relying on.
///
/// Quoting is `handoff`'s rule, not a second one: this path is typed into the user's
/// shell exactly like a handoff document's, so a path that rule refuses (a `%`,
/// `$`, backtick or quote in the profile directory) leaves the plain command — pi
/// starts, and the tab keeps the folder name.
fn compose(line: &str, extension: Option<String>) -> String {
    let Some(extension) = extension.filter(|path| is_quotable_path(path)) else {
        return line.to_string();
    };
    let rest = match line.split_once(' ') {
        Some((_, rest)) => rest.trim_start(),
        None => "",
    };
    let mut composed = format!("{PI} -e \"{extension}\"");
    if !rest.is_empty() {
        composed.push(' ');
        composed.push_str(rest);
    }
    composed
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXT: &str = r"C:\Users\me\AppData\Roaming\MultiTerminals\mt-ext-tab.ts";

    #[test]
    fn a_plain_pi_tab_loads_the_entry() {
        assert_eq!(
            compose("pi", Some(EXT.to_string())),
            r#"pi -e "C:\Users\me\AppData\Roaming\MultiTerminals\mt-ext-tab.ts""#
        );
    }

    #[test]
    fn the_handoff_prompt_stays_positional_and_last() {
        let line = compose(
            r#"pi "Read C:\Users\me\handoffs\s_1.md and continue.""#,
            Some(EXT.to_string()),
        );
        assert_eq!(
            line,
            r#"pi -e "C:\Users\me\AppData\Roaming\MultiTerminals\mt-ext-tab.ts" "Read C:\Users\me\handoffs\s_1.md and continue.""#
        );
    }

    #[test]
    fn no_other_agent_is_touched() {
        assert_eq!(with_extension("claude"), "claude");
        assert_eq!(with_extension("codex"), "codex");
        // Starts with the same two letters, which is why the name is compared whole.
        assert_eq!(
            with_extension("ping -c 1 example.com"),
            "ping -c 1 example.com"
        );
    }

    #[test]
    fn a_path_that_cannot_be_quoted_leaves_the_plain_command() {
        // `%` expands inside double quotes in cmd.exe — see `handoff::is_quotable_path`.
        assert_eq!(
            compose("pi", Some(r"C:\Users\%USERNAME%\mt-ext-tab.ts".to_string())),
            "pi"
        );
        assert_eq!(
            compose("pi", Some("C:\\a\"b\\mt-ext-tab.ts".to_string())),
            "pi"
        );
        // A tab whose entry could not be written keeps the command pi would have run.
        assert_eq!(compose("pi", None), "pi");
    }

    #[test]
    fn a_pi_line_with_no_extra_arguments_gets_no_trailing_space() {
        let line = compose("pi ", Some(EXT.to_string()));
        assert_eq!(line.trim_end(), line);
    }

}
