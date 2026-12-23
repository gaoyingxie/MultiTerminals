//! Handoff files: the document a new agent session is pointed at, and the one command
//! line the app is allowed to compose itself — ported from the Electron main process
//! at the Tauri cutover.
//!
//! The allowlist in `agents.rs` is deliberately exact — `<agent>` and nothing else —
//! because "type this into the user's shell" is the most dangerous string that crosses
//! the IPC boundary, and the renderer only ever sends values it got from
//! `list_agents()`. A handoff needs one extra word (a path), so rather than loosening
//! that match, this module composes the line from PARTS the renderer names: an agent
//! from that allowlist, and a document `handoff_command` checks is one of ours (inside
//! this app's own `handoffs` directory, and really on disk). The renderer still never
//! hands over a command line.
//!
//! **It used to remember the lines it composed** (`is_minted_command` + a bounded
//! queue), which kept the trust rule in one place but made the memory the only thing
//! standing between a restored tab and a plain shell: the queue lives in the process,
//! so after a restart `pty_create` no longer recognised the stored line, dropped it,
//! and a handoff tab came back as an empty shell wearing an agent's mark (measured
//! 2026-10-09). Parts are durable; a queue of strings is not. The same shape now
//! covers the conversation a tab was in — see `agent_session::resume_command`.
//!
//! The rules are unit-tested here, the way `tests/test-handoff.ts` pinned them for
//! the TypeScript — see the tests at the bottom, which are that file's cases.

use std::path::Path;

/// Session ids come from the renderer, so they are checked before being used as a file
/// name. `new_terminal` only ever mints `s_<base36>`, but "the renderer only sends good
/// values" is the assumption this module exists to not make.
fn is_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Same reasoning, for the agent name that is about to go on a command line.
fn is_safe_agent(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `<sessionId>-<stamp>.md`, or `None` for an id that may not be a file name.
pub fn handoff_file_name(session_id: &str, stamp: &str) -> Option<String> {
    is_safe_id(session_id).then(|| format!("{session_id}-{stamp}.md"))
}

/// The line that starts a handoff tab — the composed half of what `pty_create` types.
///
/// `dir` is this app's own `handoffs` directory, and the document has to be directly
/// inside it and really on disk. That pair is the whole trust rule for a handoff: the
/// renderer names an agent and a path, and this is what turns them into a command line,
/// exactly as `agents.rs`'s allowlist is what turns an agent name into one.
///
/// A missing file is refused rather than typed: the new session would start, be told to
/// read something that is not there, and say so — the one outcome worse than not
/// starting it is starting it to fail.
pub fn handoff_command(dir: &Path, agent: &str, file_path: &str) -> Option<String> {
    let document = Path::new(file_path);
    // `parent() == dir` and not a `starts_with`: a path one level deeper would be a
    // place this app never writes, so accepting it would be accepting a path the
    // renderer made up.
    if document.parent() != Some(dir) || !document.is_file() {
        return None;
    }
    build_handoff_command(agent, file_path)
}

/// The parts of a line an older build composed, or `None`.
///
/// `build_handoff_command`'s shape read back: `<agent> "Read <path> and continue."`.
/// Sessions written before 2026-10-09 stored the composed line in `command` (and a
/// process-local queue is what let a live tab keep using it); the state file's reader
/// turns one back into the agent and the document, so a tab created by an older build
/// still comes back as its handoff. Only the exact template is accepted — a string
/// that merely looks like a command belongs to nobody.
pub fn split_legacy_command(command: &str) -> Option<(String, String)> {
    let (agent, rest) = command.split_once(' ')?;
    if !is_safe_agent(agent) {
        return None;
    }
    let path = rest
        .strip_prefix("\"Read ")?
        .strip_suffix(" and continue.\"")?;
    is_quotable_path(path).then(|| (agent.to_string(), path.to_string()))
}

/// The line typed into the new session's shell.
///
/// Two shapes, both calling the agent with one positional argument — the agent CLIs
/// treat an argument as the initial prompt, so the new tab opens already talking about
/// the handoff instead of waiting for one.
///
/// Quoting: double quotes, because the user-data path can contain spaces and this line
/// is typed into PowerShell or bash, where they mean the same thing. A path containing
/// a character the shells would not leave alone (`"`, `$`, backtick, `!`, `%`) cannot be
/// represented, so it is refused rather than escaped — see `is_quotable_path`.
pub fn build_handoff_command(agent: &str, file_path: &str) -> Option<String> {
    if !is_safe_agent(agent) {
        return None;
    }
    if !is_quotable_path(file_path) {
        return None;
    }
    Some(format!("{agent} \"Read {file_path} and continue.\""))
}

/// A path this module is willing to put between double quotes.
///
/// Newlines and control characters are refused because they would end the command line
/// and start a second one — the one injection this shape of quoting actually permits —
/// and `"` because it would close the quote.
///
/// `$` and the backtick are refused because they interpolate INSIDE the quotes: the
/// line is typed into the user's shell, and PowerShell expands `$name` (and treats the
/// backtick as an escape) while bash expands `$name` too. Measured in the TypeScript:
/// a handoff path `C:\Users\$weird\name\h.md` reached the agent as
/// `C:\Users\<user>\h.md` — a wrong file, named with a straight face. `!` is refused
/// for bash's interactive history expansion, `%` because cmd.exe expands %NAME% inside
/// double quotes (measured with %USERNAME%). A refused handoff is a greyed-out row; a
/// handoff pointing at the wrong file is a session that confidently continues the wrong
/// work.
pub fn is_quotable_path(file_path: &str) -> bool {
    // The length bounds come from `String.length`, which is UTF-16 code units — the
    // same counter the wire protocol uses, hence the shared helper.
    let units = multiterminals_protocol::utf16_len(file_path);
    if units == 0 || units > 4096 {
        return false;
    }
    if file_path.contains(['"', '`', '$', '!', '%']) {
        return false;
    }
    !file_path
        .chars()
        .any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

pub struct HandoffWrite {
    /// Absolute path of the document the new session is told to read.
    pub file_path: String,
}

/// Write the document, or `None` when the request cannot be made safe.
///
/// The write is not best-effort: a prompt that was not written must not also be pointed
/// at, because that hands the new session a path to nothing and it will say so instead
/// of continuing the work. `None` covers the TypeScript's two failure paths — a refused
/// request and a write that threw — because the handler answers `null` for both.
///
/// It no longer composes (or remembers) the command line: the caller keeps the file path
/// on the tab and `handoff_command` builds the line at spawn time, every time. What this
/// answers is a document that is now on disk, which is the only durable half.
pub fn write_handoff(
    dir: &Path,
    session_id: &str,
    stamp: &str,
    agent: &str,
    markdown: &str,
) -> Option<HandoffWrite> {
    let name = handoff_file_name(session_id, stamp)?;
    let file_path = dir.join(name).to_string_lossy().into_owned();
    if !is_quotable_path(&file_path) {
        return None;
    }
    // The agent is checked now rather than at spawn time so a request that could never
    // compose a line fails before it writes anything.
    build_handoff_command(agent, &file_path)?;

    std::fs::create_dir_all(dir).ok()?;
    std::fs::write(&file_path, markdown).ok()?;
    Some(HandoffWrite { file_path })
}

/// The stamp the file name carries: `toISOString()` with `:` and `.` replaced by `-`.
///
/// `index.ts` composed this inline (`new Date().toISOString().replace(/[:.]/g, '-')`);
/// here it is `log::timestamp()`, which already exists for exactly this shape and is
/// already tested against what `toISOString` prints. A second date formatter would be
/// two things that must not drift, which is the trap `state_file.rs` stepped around the
/// same way.
pub fn stamp_now() -> String {
    crate::log::timestamp().replace([':', '.'], "-")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("mt-handoff-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn an_id_this_app_mints_is_accepted() {
        assert_eq!(
            handoff_file_name("s_abc123", "STAMP").as_deref(),
            Some("s_abc123-STAMP.md")
        );
    }

    #[test]
    fn a_traversal_is_refused() {
        assert!(handoff_file_name("../../etc/passwd", "x").is_none());
        assert!(handoff_file_name("..", "x").is_none());
    }

    #[test]
    fn a_separator_anywhere_is_refused() {
        for bad in ["a/b", "a\\b", "C:", "a:b"] {
            assert!(handoff_file_name(bad, "x").is_none(), "{bad}");
        }
    }

    #[test]
    fn empty_over_long_and_punctuated_ids_are_refused() {
        assert!(handoff_file_name("", "x").is_none());
        assert!(handoff_file_name(&"a".repeat(65), "x").is_none());
        assert!(handoff_file_name("s id", "x").is_none());
        assert!(handoff_file_name("s.id", "x").is_none());
        // The shape the renderer really mints, at the length bound.
        assert!(handoff_file_name(&format!("s_{}", "a".repeat(62)), "x").is_some());
    }

    #[test]
    fn the_shape_is_the_agent_then_one_quoted_path() {
        assert_eq!(
            build_handoff_command("claude", "C:\\a b\\h.md").as_deref(),
            Some("claude \"Read C:\\a b\\h.md and continue.\"")
        );
    }

    #[test]
    fn the_composed_line_is_never_bare() {
        // The allowlist in `agents.rs` accepts `claude` and nothing more, and the bare
        // form is what a `+`-menu tab stores. A handoff's line must not collapse into
        // it: the two are the same tab as far as everything else is concerned, and the
        // document is the only thing that says which is which.
        let built = build_handoff_command("claude", "C:\\h.md").unwrap();
        assert_ne!(built, "claude");
    }
    #[test]
    fn an_agent_with_anything_but_its_name_in_it_is_refused() {
        for bad in [
            "claude; rm -rf /",
            "Claude",
            "claude extra",
            "",
            "claude|",
            "claude\"x",
        ] {
            assert!(build_handoff_command(bad, "C:\\h.md").is_none(), "{bad}");
        }
    }

    #[test]
    fn a_path_that_would_close_the_quote_is_refused_not_escaped() {
        assert!(build_handoff_command("claude", "C:\\a\"b\\h.md").is_none());
    }

    #[test]
    fn a_path_the_shells_would_interpolate_inside_the_quote_is_refused() {
        for bad in [
            "C:\\$weird\\h.md",
            "C:\\a`b\\h.md",
            "C:\\a!b\\h.md",
            "C:\\a%b\\h.md",
        ] {
            assert!(build_handoff_command("claude", bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_path_that_would_end_the_line_and_start_another_is_refused() {
        assert!(build_handoff_command("claude", "C:\\a\nb\\h.md").is_none());
        assert!(build_handoff_command("claude", "C:\\a\r\nb\\h.md").is_none());
        assert!(build_handoff_command("claude", "C:\\a\u{7f}b\\h.md").is_none());
    }

    #[test]
    fn an_empty_or_absurdly_long_path_is_refused() {
        assert!(build_handoff_command("claude", "").is_none());
        assert!(build_handoff_command("claude", &format!("C:\\{}", "a".repeat(5000))).is_none());
        assert!(build_handoff_command("claude", &format!("C:\\{}", "a".repeat(4000))).is_some());
    }

    #[test]
    fn a_windows_path_with_spaces_and_backslashes_is_fine() {
        assert!(is_quotable_path(
            "C:\\Users\\A B\\AppData\\Roaming\\MultiTerminals\\handoffs\\h.md"
        ));
    }

    #[test]
    fn a_good_request_writes_the_file_and_leaves_it_composable() {
        let file = tmp("good.md");
        let dir = file.parent().unwrap();
        let written = write_handoff(dir, "s_test1", "STAMP", "claude", "# hello").unwrap();
        assert!(written.file_path.ends_with("s_test1-STAMP.md"));
        assert_eq!(
            std::fs::read_to_string(&written.file_path).unwrap(),
            "# hello"
        );
        // What gets typed is composed from the path the caller just got back — that
        // pair is what a handoff tab stores, and it has to survive a restart, so the
        // test goes through the same door `pty_create` does.
        assert_eq!(
            handoff_command(dir, "claude", &written.file_path),
            Some(format!(
                "claude \"Read {} and continue.\"",
                written.file_path
            )),
        );
        std::fs::remove_file(&written.file_path).ok();
    }

    #[test]
    fn a_document_outside_this_apps_own_directory_is_refused() {
        // The trust rule for a handoff: the renderer names a path, and the only paths
        // it may name are documents this app wrote. Its own directory is what says so.
        let dir = std::env::temp_dir().join(format!("mt-handoff-dir-{}", std::process::id()));
        let elsewhere = std::env::temp_dir().join(format!("mt-handoff-out-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let outside = elsewhere.join("h.md");
        std::fs::write(&outside, "# hi").unwrap();

        assert!(handoff_command(&dir, "claude", outside.to_str().unwrap()).is_none());
        // A file that exists but is one level deeper is refused too: this app never
        // writes there, so a path like that was made up.
        let nested = dir.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        let deep = nested.join("h.md");
        std::fs::write(&deep, "# hi").unwrap();
        assert!(handoff_command(&dir, "claude", deep.to_str().unwrap()).is_none());

        // …and the same path inside the directory is accepted, so the refusals above
        // are about the directory and not about the file.
        let inside = dir.join("h.md");
        std::fs::write(&inside, "# hi").unwrap();
        assert!(handoff_command(&dir, "claude", inside.to_str().unwrap()).is_some());

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&elsewhere).ok();
    }

    #[test]
    fn a_document_that_is_gone_is_refused_rather_than_pointed_at() {
        let dir = std::env::temp_dir().join(format!("mt-handoff-gone-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("never-written.md");
        assert!(handoff_command(&dir, "claude", missing.to_str().unwrap()).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_line_an_older_build_composed_reads_back_into_its_parts() {
        // Sessions written before 2026-10-09 kept the composed line; the state file's
        // reader turns it back into the agent and the document.
        let built = build_handoff_command("codex", "C:\\a b\\s_x-STAMP.md").unwrap();
        assert_eq!(
            split_legacy_command(&built),
            Some(("codex".to_string(), "C:\\a b\\s_x-STAMP.md".to_string())),
        );
    }

    #[test]
    fn nothing_that_is_not_exactly_this_template_reads_back() {
        for bad in [
            "claude",
            "claude \"Read\"",
            "claude \"Read C:\\h.md and continue\"",
            "claude Read C:\\h.md and continue.",
            "claude \"Read C:\\h.md and continue.\" extra",
            "Claude \"Read C:\\h.md and continue.\"",
            "claude \"Read C:\\h$md and continue.\"",
        ] {
            assert_eq!(split_legacy_command(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_refused_request_writes_nothing_at_all() {
        let dir = std::env::temp_dir().join(format!("mt-handoff-refuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(write_handoff(&dir, "../escape", "STAMP", "claude", "# hi").is_none());
        assert!(write_handoff(&dir, "s_ok", "STAMP", "not an agent", "# hi").is_none());
        assert!(write_handoff(&dir, "s_ok", "STAMP", "claude", "# hi").is_some());
        let files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(files.len(), 1, "only the accepted request may leave a file");
        assert!(files[0]
            .file_name()
            .to_string_lossy()
            .starts_with("s_ok-STAMP"));
    }

    #[test]
    fn the_directory_is_created_if_it_is_not_there() {
        let dir = std::env::temp_dir()
            .join(format!("mt-handoff-mkdir-{}", std::process::id()))
            .join("handoffs");
        std::fs::remove_dir_all(&dir).ok();
        let written = write_handoff(&dir, "s_a", "STAMP", "codex", "# hi").unwrap();
        assert!(Path::new(&written.file_path).exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_stamp_is_a_file_name() {
        // `stamp_now` is `log::timestamp` with the two characters a Windows file name
        // cannot carry replaced; the shape is pinned there and reused here.
        let stamp = stamp_now();
        assert_eq!(stamp.len(), 24, "{stamp}");
        assert!(!stamp.contains(':') && !stamp.contains('.'), "{stamp}");
        assert!(handoff_file_name("s_a", &stamp).is_some());
    }
}
