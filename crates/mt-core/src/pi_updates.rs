//! Whether a newer pi — or newer extension packages — is what a terminal would announce.
//!
//! # Why this is a process and not a request
//!
//! `pi --mode rpc` has no "is there an update" question, and the two boxes a terminal
//! pi prints at startup are assembled from code inside pi: `checkForNewPiVersion`
//! fetches `https://pi.dev/api/latest-version` and compares it with the installed
//! version, and `DefaultPackageManager.checkForAvailableUpdates` resolves the packages
//! named in the user's and the project's settings against npm and git. Both are pi's
//! own rules — which scope wins, which source is pinned, which is a local path — so
//! `pi-updates.mjs` calls them rather than the app re-deriving them. Same reason
//! `pi_resources` asks pi's loader instead of scanning folders.
//!
//! # Cost, and why this cache has a deadline
//!
//! Measured 2026-11-25 on pi 1.5.2 with four configured packages: 7.2 s in total (1.9 s
//! to import pi, 0.6 s for the version check, 4.7 s for the package check). The card
//! draws without it and fills the boxes in when the answer lands.
//!
//! # Why there is no cache
//!
//! The first version kept one answer per directory for ten minutes, and the first
//! reader to run `pi update` inside that window saw the card announce 1.6.0 as
//! "available" right next to a title that already said 1.6.0 (2026-11-25 16:26).
//! The title comes from `agent_status`, the boxes from this probe, so the two
//! disagreed. A notice is only worth drawing while it is true, and one probe per
//! empty session is the cadence a terminal pi has — it checks once per start. The
//! renderer already keeps a repainting card from asking twice, so the only thing a
//! cache saved was the second tab opened in the same minute; the only thing it cost
//! was being wrong exactly when the reader had just fixed the problem.
//!
//! # Failure policy
//!
//! `Err` means "no boxes", never a broken tab: no node, a pi without the package
//! manager, an unreachable registry. A guess would be worse than the silence — the
//! answer names a version to install.

use serde_json::Value;

use crate::pi_resources::run_probe;

const PROBE_FILE: &str = "pi-updates.mjs";
const PROBE_SOURCE: &str = include_str!("../../../extensions/pi-updates.mjs");
const MARKER: &str = "__PI_UPDATES__";

/// What pi would announce for `cwd`, from one probe run. See the module comment for
/// why nothing is cached.
pub fn updates(cwd: &str) -> Result<Value, String> {
    run_probe(
        cwd,
        PROBE_FILE,
        PROBE_SOURCE,
        None,
        MARKER,
        "pi did not report its update state",
        "The update state is not JSON",
    )
}

#[cfg(test)]
mod tests {
    use super::MARKER;

    // The probe prints a marker so an npm notice or a warning cannot be mistaken for
    // the answer — the same reason the reader takes the LAST line: the package check
    // writes its failures to stderr, but npm has been known to write to both.
    #[test]
    fn the_answer_is_the_line_behind_the_marker() {
        let stdout = "npm notice\n__PI_UPDATES__{\"latest\":\"1.6.0\"}\n";
        let line = stdout.lines().rev().find_map(|line| line.strip_prefix(MARKER));
        assert_eq!(line, Some("{\"latest\":\"1.6.0\"}"));
    }

    #[test]
    fn a_line_without_the_marker_is_not_an_answer() {
        assert_eq!("ExperimentalWarning\n".lines().find_map(|l| l.strip_prefix(MARKER)), None);
    }
}
