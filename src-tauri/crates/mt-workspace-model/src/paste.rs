//! How to hand file paths to whatever is running in a terminal.
//!
//! Pure port of `src/shared/paste.ts` (formatting rules only; clipboard I/O is
//! not part of this crate).

/// Join paths the way the far end takes them apart: space-separated, and bare.
///
/// No quoting, and that is the whole point: the far end (Claude Code) splits a
/// paste on `text.split(/ (?=\/|[A-Za-z]:\\)/)` and a quote after the separator
/// stops that split dead. Not newline-separated either: xterm's paste path
/// turns every `\n` into `\r`.
pub fn for_prompt<S: AsRef<str>>(paths: &[S]) -> String {
    paths
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(" ")
}
