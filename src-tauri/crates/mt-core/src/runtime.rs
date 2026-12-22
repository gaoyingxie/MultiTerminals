//! Where the daemon binary is started FROM — `daemonRuntime.ts`'s reason, in a fraction of
//! the code.
//!
//! The daemon must not run from the installed copy of itself. The installer has to replace
//! that file, and Windows will not delete or overwrite a file that is executing: the
//! upgrade either fails outright or force-kills the daemon, and killing it takes every
//! terminal with it — the exact thing the daemon exists to prevent
//! (`docs/tauri-migration.md`, hard constraint 1; the Electron build learned this the hard
//! way and the installer's "kill the daemon" step is recorded in memory).
//!
//! So the sidecar shipped next to the app (`bundle.externalBin`) is a SOURCE. On first run
//! this module copies it into the data directory, under a directory named after the app's
//! version, and the daemon is started from there. The installer may then do as it likes to
//! the install directory.
//!
//! # What the TypeScript did that this does not
//!
//! `daemonRuntime.ts` (511 lines) had to conjure a Node runtime out of Electron: copy
//! `MultiTerminals.exe` under a different name, hard-link `icudtl.dat`, `snapshot_blob.bin`
//! and `v8_context_snapshot.bin` beside it, and start it with `ELECTRON_RUN_AS_NODE=1`. All
//! of that exists because Node could not be shipped as one file. The Rust daemon IS one
//! file, so the whole mechanism is `std::fs::copy` — and the phase 5 deletion list has the
//! other 511 lines.
//!
//! What survived is the two things that were about the *installer* rather than about
//! Electron: the private copy, and the record of which copy a running daemon came from (so
//! a launch does not prune the directory out from under it).

use std::path::{Path, PathBuf};

/// The daemon's name in development, where `cargo build` puts it beside the app.
const DEV_NAME: &str = "multiterminals-daemon.exe";
/// The name Tauri gives the sidecar in an install: `externalBin: ["binaries/daemon"]` is
/// copied next to the app with the target triple stripped.
const BUNDLED_NAME: &str = "daemon.exe";
/// The name this module gives the private copy. It keeps the development name, so a path in
/// a log line or a process listing says which program it is.
const PRIVATE_NAME: &str = "multiterminals-daemon.exe";

/// Where the installer puts MT's own ConPTY (`bundle.resources`).
const CONPTY_DIR: &str = "conpty";
/// What that directory has to contain, and what has to travel with the private copy.
///
/// Both or neither. `portable-pty` loads `conpty.dll` from beside the daemon when it is
/// there, and a `conpty.dll` without an `OpenConsole.exe` beside it loads and then fails to
/// start a console — every session broken, where the system ConPTY would have worked.
const CONPTY_FILES: [&str; 2] = ["conpty.dll", "OpenConsole.exe"];

pub struct DaemonRuntime {
    /// The binary to start.
    pub exe: PathBuf,
    /// Where to record that a daemon is running from this directory, if the binary is one
    /// this module copied out. `None` for the development/override paths, which nothing
    /// prunes.
    in_use: Option<PathBuf>,
}

impl DaemonRuntime {
    /// Record which process is running from this directory.
    ///
    /// Written after the spawn, when the pid is known — and read by `prune` on the next
    /// launch, which is the only thing that deletes these directories. A launch that ADOPTS
    /// a daemon from an older version's directory must not remove that directory: the
    /// daemon is running from it, and on Windows the files of a running process cannot be
    /// deleted anyway (the attempt leaves the directory half-removed).
    pub fn mark_in_use(&self, pid: u32) {
        let Some(path) = &self.in_use else { return };
        let record = format!("{{\"pid\":{pid}}}");
        if let Err(e) = std::fs::write(path, record) {
            crate::log::log(
                "pty",
                "could not record which daemon is in use",
                Some(&e.to_string()),
            );
        }
    }

    /// The runtime directory this binary lives in, when it is a private copy.
    #[cfg(test)]
    fn dir(&self) -> Option<&Path> {
        self.in_use.as_deref().and_then(Path::parent)
    }
}

/// Find the daemon to start, copying it out of the install directory if need be.
pub fn resolve(data_dir: &Path) -> Option<DaemonRuntime> {
    // The override comes first and is used AS GIVEN: the suites point it at the binary they
    // just built, and copying that somewhere else would mean testing a different file than
    // the one under test.
    if let Ok(raw) = std::env::var("MT_DAEMON_EXE") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(DaemonRuntime {
                exe: PathBuf::from(trimmed),
                in_use: None,
            });
        }
    }

    // In development the daemon is beside the app and there is nothing to protect from an
    // installer, so it is used where it is.
    let sibling = app_sibling(DEV_NAME);
    if let Some(path) = sibling.filter(|p| p.exists()) {
        // Tauri copies `bundle.resources` into `target\<profile>\conpty\`, but `portable-pty`
        // looks beside the daemon executable, flat. Without this a dev run quietly gets the
        // system ConPTY while the installer gets ours — the difference shows up as a pi that
        // cannot see the reported colours, in the exact build a developer tests by hand.
        if let (Some(from), Some(dir)) = (app_sibling(CONPTY_DIR), path.parent()) {
            copy_conpty(&from, dir);
        }
        return Some(DaemonRuntime {
            exe: path,
            in_use: None,
        });
    }
    let source = app_sibling(BUNDLED_NAME).filter(|p| p.exists())?;
    let dir = data_dir.join("runtime").join(env!("CARGO_PKG_VERSION"));
    let exe = dir.join(PRIVATE_NAME);
    if !exe.exists() {
        if let Err(e) = copy_out(&source, &dir, &exe) {
            crate::log::log(
                "pty",
                "could not copy the daemon beside the workspace; starting it from the install directory",
                Some(&e.to_string()),
            );
            return Some(DaemonRuntime {
                exe: source,
                in_use: None,
            });
        }
    }
    // Outside the `if`: a run that copied the exe and then died before the ConPTY files
    // must still get them, and every step here skips work that is already done.
    if let Some(from) = app_sibling(CONPTY_DIR) {
        copy_conpty(&from, &dir);
    }
    Some(DaemonRuntime {
        exe,
        in_use: Some(dir.join("in-use.json")),
    })
}

/// Copy the daemon out, creating the runtime directory on the way (`copy_file_once` has the
/// reasons for the staging name and for treating an existing copy as success).
fn copy_out(source: &Path, dir: &Path, exe: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    copy_file_once(source, exe)
}

/// Bring MT's own ConPTY along with the private copy of the daemon.
///
/// `portable-pty` loads `conpty.dll` from beside the daemon executable when one is there
/// (verified: the load is relative to the executable's directory, not the working
/// directory) and falls back to the system ConPTY otherwise. So the pair has to sit in the
/// runtime directory, next to the copy that is actually started — and every failure here is
/// a fallback, not an error: the system ConPTY is what every install before this one used.
fn copy_conpty(from: &Path, dir: &Path) {
    let missing: Vec<&str> = CONPTY_FILES
        .iter()
        .copied()
        .filter(|name| !from.join(name).exists())
        .collect();
    if missing.len() == CONPTY_FILES.len() {
        // Nothing was shipped: the system ConPTY is the answer, and saying so once per
        // launch is noise.
        return;
    }
    if !missing.is_empty() {
        crate::log::log(
            "pty",
            "the ConPTY install is incomplete; every session uses the system one",
            Some(&format!("missing {}", missing.join(", "))),
        );
        return;
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        crate::log::log(
            "pty",
            "could not prepare the daemon's directory for the ConPTY files",
            Some(&e.to_string()),
        );
        return;
    }
    for name in CONPTY_FILES {
        if let Err(e) = copy_file_once(&from.join(name), &dir.join(name)) {
            crate::log::log(
                "pty",
                &format!(
                    "could not copy {name} beside the daemon; every session uses the system ConPTY"
                ),
                Some(&e.to_string()),
            );
            // Scratch what landed: a `conpty.dll` without its `OpenConsole.exe` is worse
            // than none at all.
            for name in CONPTY_FILES {
                let _ = std::fs::remove_file(dir.join(name));
            }
            return;
        }
    }
}

/// Copy a file unless a complete copy is already there.
///
/// Through a `.part` name and a rename, for the reason `copy_out` does it: two launches can
/// arrive together, and neither a reader nor `LoadLibrary` should ever see half a file.
fn copy_file_once(source: &Path, dest: &Path) -> std::io::Result<()> {
    if dest.exists() {
        return Ok(());
    }
    let staging = dest.with_file_name(format!(
        "{}.part",
        dest.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    std::fs::copy(source, &staging)?;
    match std::fs::rename(&staging, dest) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&staging);
            if dest.exists() {
                Ok(())
            } else {
                Err(e)
            }
        }
    }
}

/// Remove private copies whose daemon is gone.
///
/// One directory per release accumulates otherwise, at ~2 MB each. A directory is kept when
/// its `in-use.json` names a live process; anything else goes, including a directory left
/// behind by a crash between the copy and the spawn.
pub fn prune(data_dir: &Path) {
    let root = data_dir.join("runtime");
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };

    let current = env!("CARGO_PKG_VERSION");
    // One snapshot for every directory rather than one per directory: same answer, one walk.
    let alive: Vec<u32> = crate::agent_process::read_process_table()
        .into_iter()
        .map(|row| row.pid)
        .collect();

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == current || !entry.path().is_dir() {
            continue;
        }
        if let Some(pid) = in_use_pid(&entry.path()) {
            if alive.contains(&pid) {
                continue;
            }
        }
        if let Err(e) = std::fs::remove_dir_all(entry.path()) {
            crate::log::log(
                "pty",
                "could not remove an unused daemon copy",
                Some(&e.to_string()),
            );
        }
    }
}

/// The pid a directory's `in-use.json` names, if it names one that could be a process.
fn in_use_pid(dir: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(dir.join("in-use.json")).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let pid = value.get("pid")?.as_u64()?;
    (pid > 0 && pid <= u64::from(u32::MAX)).then_some(pid as u32)
}

/// A file beside this executable.
fn app_sibling(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(exe.parent()?.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mt-runtime-test-{}-{name}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_copy_is_made_once_and_reused_afterwards() {
        let data = tmp("copy");
        let source = data.join("source-daemon.exe");
        std::fs::write(&source, b"binary").unwrap();
        let dir = data.join("runtime").join("1.2.3");
        let exe = dir.join(PRIVATE_NAME);

        copy_out(&source, &dir, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"binary");

        // A second call with a different source leaves the existing copy alone: the
        // directory is named after the version, so its contents cannot have changed.
        std::fs::write(&source, b"changed").unwrap();
        copy_out(&source, &dir, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"binary");
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn a_copy_leaves_no_staging_file_behind() {
        let data = tmp("race");
        let source = data.join("source-daemon.exe");
        std::fs::write(&source, b"binary").unwrap();
        let dir = data.join("runtime").join("1.2.3");
        let exe = dir.join(PRIVATE_NAME);

        copy_out(&source, &dir, &exe).unwrap();

        let staged: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".part"))
            .collect();
        assert!(staged.is_empty(), "{staged:?}");
        // A destination that is already there wins, and is not overwritten by a later call
        // — the losing side of a real race, which is a rename onto an existing file.
        std::fs::write(&exe, b"winner").unwrap();
        copy_out(&source, &dir, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"winner");
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn the_conpty_pair_travels_with_the_copy() {
        let data = tmp("conpty-copy");
        let install = data.join(CONPTY_DIR);
        std::fs::create_dir_all(&install).unwrap();
        for name in CONPTY_FILES {
            std::fs::write(install.join(name), b"microsoft").unwrap();
        }
        let dir = data.join("runtime").join("1.2.3");

        copy_conpty(&install, &dir);

        for name in CONPTY_FILES {
            assert_eq!(
                std::fs::read(dir.join(name)).unwrap(),
                b"microsoft",
                "{name}"
            );
        }
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn half_a_conpty_is_no_conpty() {
        // `conpty.dll` alone would load and then fail to start a console, which is worse
        // than the system ConPTY: neither file is copied, and nothing is logged as fatal.
        let data = tmp("conpty-half");
        let install = data.join(CONPTY_DIR);
        std::fs::create_dir_all(&install).unwrap();
        std::fs::write(install.join("conpty.dll"), b"microsoft").unwrap();
        let dir = data.join("runtime").join("1.2.3");

        copy_conpty(&install, &dir);

        assert!(
            !dir.join("conpty.dll").exists(),
            "the dll does not travel alone"
        );
        assert!(!dir.join("OpenConsole.exe").exists());
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn an_install_without_a_conpty_directory_is_left_alone() {
        // Every install before this change looks like this, and it has to keep starting.
        let data = tmp("conpty-absent");
        let dir = data.join("runtime").join("1.2.3");
        copy_conpty(&data.join(CONPTY_DIR), &dir);
        assert!(
            !dir.exists(),
            "nothing to copy means no directory is created"
        );
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn the_sweep_removes_copies_whose_daemon_is_gone_and_keeps_the_live_one() {
        let data = tmp("prune");
        let root = data.join("runtime");
        let current = root.join(env!("CARGO_PKG_VERSION"));
        let stale = root.join("0.0.1-old");
        let live = root.join("0.0.2-live");
        for dir in [&current, &stale, &live] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(PRIVATE_NAME), b"binary").unwrap();
        }
        // This process is the live one; a pid that cannot exist is the other.
        std::fs::write(
            live.join("in-use.json"),
            format!("{{\"pid\":{}}}", std::process::id()),
        )
        .unwrap();
        std::fs::write(stale.join("in-use.json"), r#"{"pid":4294967295}"#).unwrap();

        prune(&data);

        assert!(current.exists(), "the running version is never touched");
        assert!(live.exists(), "a copy whose daemon is alive is kept");
        assert!(!stale.exists(), "a copy whose daemon is gone is removed");
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn a_directory_with_no_record_at_all_is_removed_too() {
        // A crash between the copy and the spawn leaves exactly this.
        let data = tmp("no-record");
        let orphan = data.join("runtime").join("0.0.3-crashed");
        std::fs::create_dir_all(&orphan).unwrap();
        prune(&data);
        assert!(!orphan.exists());
        std::fs::remove_dir_all(&data).ok();
    }

    #[test]
    fn a_record_that_is_not_a_usable_pid_is_treated_as_no_record() {
        let dir = tmp("bad-record");
        std::fs::write(dir.join("in-use.json"), "not json").unwrap();
        assert_eq!(in_use_pid(&dir), None);
        std::fs::write(dir.join("in-use.json"), r#"{"pid":0}"#).unwrap();
        assert_eq!(in_use_pid(&dir), None);
        std::fs::write(dir.join("in-use.json"), r#"{"pid":42}"#).unwrap();
        assert_eq!(in_use_pid(&dir), Some(42));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_override_is_used_exactly_as_given() {
        // The suites' path: no copy, no record, the binary they built.
        std::env::set_var(
            "MT_DAEMON_EXE",
            "  G:\\somewhere\\multiterminals-daemon.exe  ",
        );
        let resolved = resolve(Path::new("C:\\data")).unwrap();
        assert_eq!(
            resolved.exe,
            PathBuf::from("G:\\somewhere\\multiterminals-daemon.exe")
        );
        assert!(
            resolved.dir().is_none(),
            "an override is never copied or pruned"
        );
        std::env::remove_var("MT_DAEMON_EXE");
    }
}
