//! Resolving executables the way a shell would — ported from the Electron main
//! process at the Tauri cutover.
//!
//! Two traps this exists to avoid, both measured on this machine and both still
//! true under Tauri:
//!
//! 1. **An app launched from Explorer or the Start Menu does not inherit a dev
//!    shell's PATH.** Something that works under `npm run dev` can be missing
//!    entirely in a packaged build.
//! 2. **A stat on `%LOCALAPPDATA%\Microsoft\WindowsApps` fails**, because that
//!    alias directory is ACL-protected. A PATH scan that treats a stat failure as
//!    "not found" reports "no pwsh" on a machine that has PowerShell 7. So a
//!    `where.exe` fallback backs up the fast scan — but only where that failure can
//!    actually happen: see `os_may_know_better`, which is what turned nine `cmd.exe`
//!    spawns per boot into none on a machine that simply lacks nine editors. A machine
//!    that denies us that directory keeps the old cost, because it genuinely cannot tell.
//!
//! The caching is kept, and matters more here than it did in Node: the shell list,
//! the agent list and the openers each ask repeatedly, and every miss costs a
//! `cmd.exe` spawn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// `CREATE_NO_WINDOW`. Without it a console flashes on the user's screen every
/// time the app asks `where.exe` something.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn cache() -> &'static Mutex<HashMap<String, Option<String>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
thread_local! {
    /// How many `where.exe` spawns this thread has caused. Tests only: the gate's whole
    /// point is a subprocess that never runs, and counting it says so exactly, where the
    /// wall clock this used to measure says it only as well as the machine is idle.
    static WHERE_SPAWNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn where_spawns() -> usize {
    WHERE_SPAWNS.with(std::cell::Cell::get)
}

/// A stat that answers "is this a usable file here", swallowing every failure.
///
/// EACCES on an alias directory, ENOENT, a loop — all of them mean the same thing
/// to the caller.
pub fn is_file(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file()).unwrap_or(false)
}

/// The same stat, for a DIRECTORY — and it exists because the two are not
/// interchangeable and were once confused here.
///
/// `hydrate_structure` asked `is_file` about a project's folder, which is a
/// directory, so every project in the Tauri shell came back `exists: false`: the
/// sidebar drew its "missing" badge, the git probe was skipped (no branch on the row)
/// and the project menu lost its `Open locally` row, because the renderer hides that
/// on a folder it believes is gone. Seven failing checks in `test-clicks`, and none of
/// them pointed at this function. The Electron main process asked `isDirectory`, and
/// this is that.
pub fn is_dir(p: &Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false)
}

/// Fast path: walk PATH ourselves. No subprocess.
fn scan_path(exe: &str) -> Option<String> {
    let path_env = std::env::var("PATH")
        .or_else(|_| std::env::var("Path"))
        .unwrap_or_default();
    let suffixes = suffixes_for(exe);

    for raw in std::env::split_paths(&path_env) {
        // `split_paths` already drops the quotes a PATH entry may carry
        // ("C:\Program Files\Git\cmd" arrives quoted on some installs); the trim
        // is for the trailing space that survives a hand-edited PATH.
        let dir = PathBuf::from(raw.to_string_lossy().trim());
        if dir.as_os_str().is_empty() {
            continue;
        }

        let base = dir.join(exe);
        for suffix in &suffixes {
            let candidate = PathBuf::from(format!("{}{suffix}", base.display()));
            if is_file(&candidate) {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
        if is_file(&base) {
            return Some(base.to_string_lossy().into_owned());
        }
    }
    None
}

/// The extensions a bare name has to be tried with: `%PATHEXT%` on Windows, and a
/// single empty suffix elsewhere.
///
/// One `;`-separated string on Windows, not a path-list: PATHEXT is not a PATH and must
/// not be split with the platform delimiter. Shared by the PATH scan and the alias-dir
/// probe so the two cannot drift into trying different spellings of the same name.
fn suffixes_for(exe: &str) -> Vec<String> {
    if cfg!(windows) && Path::new(exe).extension().is_none() {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
            .split(';')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect()
    } else {
        vec![String::new()]
    }
}

/// Whether the OS's own lookup can still say something our scan could not.
///
/// `where.exe` searches the same PATH this scan just walked. It differs in exactly two
/// ways: it also looks in the current directory, and it can see an App Execution Alias in
/// a directory whose entries deny us a stat. The first is a hazard rather than a feature
/// (an `ls.exe` in whatever folder the app was started from would win); the second is the
/// whole reason the fallback exists. So the OS is asked only when our own answer could be
/// wrong — never when the alias directory is readable and simply does not hold the name.
///
/// That distinction is the boot payload: nine editors nobody installed used to be nine
/// `cmd.exe` cold starts at 107-167 ms each (measured 2026-11-06), all of them spent
/// confirming "not installed" about something a five-millisecond stat could have said.
///
/// A machine that denies us the alias directory (`alias_dir_readable() == false`) keeps the
/// old cost: a name we cannot see is indistinguishable from a name that is not there, so the
/// OS has to be asked. The saving is real only where the stat works — which is the common
/// case, and the one that produced nine spawns here.
fn os_may_know_better(alias_dir_readable: bool, in_alias_dir: bool) -> bool {
    !alias_dir_readable || in_alias_dir
}

#[cfg(windows)]
fn alias_dir() -> Option<PathBuf> {
    let base = std::env::var("LOCALAPPDATA")
        .ok()
        .filter(|v| !v.trim().is_empty())?;
    Some(Path::new(&base).join("Microsoft").join("WindowsApps"))
}

/// `false` when the directory cannot be listed at all — the ACL case, where the OS is
/// the only one who can answer.
#[cfg(windows)]
fn alias_dir_readable() -> bool {
    alias_dir()
        .map(|dir| std::fs::read_dir(dir).is_ok())
        .unwrap_or(false)
}

/// Whether a stub with one of the name's extensions sits in the alias directory.
///
/// An entry that exists but cannot be inspected counts as "maybe", which sends the caller
/// to the OS rather than to a wrong "absent". `symlink_metadata` because an alias *is* a
/// reparse point and following it is not the question being asked.
#[cfg(windows)]
fn present_in_alias_dir(exe: &str) -> bool {
    let Some(dir) = alias_dir() else {
        return false;
    };
    for suffix in suffixes_for(exe) {
        match std::fs::symlink_metadata(dir.join(format!("{exe}{suffix}"))) {
            Ok(_) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return true,
        }
    }
    false
}

#[cfg(not(windows))]
fn alias_dir_readable() -> bool {
    false
}

#[cfg(not(windows))]
fn present_in_alias_dir(_exe: &str) -> bool {
    false
}

/// Fallback: ask the OS. `where` knows about app-execution aliases and
/// ACL-protected directories that a plain stat cannot see.
fn via_where(exe: &str) -> Option<String> {
    // `where.exe` writes in the OEM/ANSI code page (936 on a Chinese Windows), not
    // UTF-8. Decoding it as UTF-8 turns a non-ASCII install path into replacement
    // characters, and that garbage path is then handed to the pty. Asking cmd to
    // switch the console to 65001 first makes the output decodable as UTF-8.
    //
    // `exe` is always one of our own literals, but the check keeps the shell
    // interpolation honest.
    if exe.is_empty()
        || !exe
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        return None;
    }

    #[cfg(test)]
    WHERE_SPAWNS.with(|count| count.set(count.get() + 1));

    #[cfg(windows)]
    let output = {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("cmd")
            .args(["/d", "/s", "/c", &format!("chcp 65001>nul && where {exe}")])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    };
    #[cfg(not(windows))]
    let output = std::process::Command::new("which").arg(exe).output();

    let output = output.ok()?;
    if !output.status.success() {
        return None;
    }
    first_line(&String::from_utf8_lossy(&output.stdout))
}

fn first_line(out: &str) -> Option<String> {
    // `where` already proved the path is launchable, so trust it rather than
    // re-statting — a stat would fail on the very aliases this fallback exists to
    // handle.
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.to_string())
}

/// Absolute path to an executable, or `None`. Results are cached for the process.
pub fn which(exe: &str) -> Option<String> {
    let key = exe.to_lowercase();
    if let Ok(guard) = cache().lock() {
        if let Some(hit) = guard.get(&key) {
            return hit.clone();
        }
    }

    let found = scan_path(exe).or_else(|| {
        if os_may_know_better(alias_dir_readable(), present_in_alias_dir(exe)) {
            via_where(exe)
        } else {
            None
        }
    });

    // A poisoned lock would mean another thread panicked while holding it; the
    // cache is an optimisation, so losing it is not worth failing over.
    if let Ok(mut guard) = cache().lock() {
        guard.insert(key, found.clone());
    }
    found
}

/// First path in the list that exists — for well-known install locations.
pub fn first_existing(paths: &[String]) -> Option<String> {
    paths.iter().find(|p| is_file(Path::new(p))).cloned()
}

/// `%NAME%`, or the value Windows has used since 3.x when it is unset or blank.
///
/// The fallback is not decoration: a packaged app started from Explorer or the Start
/// Menu does not inherit a dev shell's environment, which is the same trap this module
/// exists for.
pub fn env_path(name: &str, fallback: &str) -> PathBuf {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
        _ => PathBuf::from(fallback),
    }
}

/// Where Windows installs 64-bit programs.
pub fn program_files() -> PathBuf {
    env_path("ProgramFiles", "C:\\Program Files")
}

/// Where Windows installs 32-bit programs.
pub fn program_files_x86() -> PathBuf {
    env_path("ProgramFiles(x86)", "C:\\Program Files (x86)")
}

/// `%LOCALAPPDATA%`, or `None` when it is unset or blank.
///
/// `None` rather than a guessed directory: a per-user install root is only worth
/// looking in when there is one, and joining `Programs` onto an empty string would
/// produce a relative path that `first_existing` would then stat from the working
/// directory.
pub fn local_app_data() -> Option<PathBuf> {
    match std::env::var("LOCALAPPDATA") {
        Ok(v) if !v.trim().is_empty() => Some(PathBuf::from(v)),
        _ => None,
    }
}

/// Which of a candidate's two sources wins: the one on PATH, or the install
/// locations it is known to hide in.
///
/// PATH is the default authority — it is what the user's own `which` would say —
/// and the install locations are the fallback for a program that never put itself
/// there. `installer_first` flips that, for the candidates where PATH is the thing
/// that gets it wrong: `bash.exe` is the case, because `<Git>\usr\bin` on PATH is
/// the raw MSYS binary while `<Git>\bin` is the launcher Git's own shortcut runs.
///
/// Both sides are closures because finding them is not free — the shell list stats
/// a handful of paths, the openers glob install directories — and the loser of the
/// comparison never has to be looked for at all.
pub fn preferred_source(
    on_path: impl FnOnce() -> Option<String>,
    install_locations: impl FnOnce() -> Option<String>,
    installer_first: bool,
) -> Option<String> {
    if installer_first {
        install_locations().or_else(on_path)
    } else {
        on_path().or_else(install_locations)
    }
}

#[cfg(test)]
mod tests {
    use super::{os_may_know_better, suffixes_for, which};

    // The gate, as one table. The two rows that earned it are the last ones: a readable
    // alias directory that does not hold the name — the nine editors nobody installed,
    // which used to cost nine `cmd.exe` cold starts per boot — and one that does.
    #[test]
    fn the_os_is_asked_only_when_it_could_know_better() {
        assert!(
            os_may_know_better(false, false),
            "an unreadable alias directory is the whole reason `where.exe` exists here"
        );
        assert!(os_may_know_better(false, true));
        assert!(
            os_may_know_better(true, true),
            "the alias is there, so the OS can resolve what our stat could not"
        );
        assert!(
            !os_may_know_better(true, false),
            "readable and absent: a spawn would only confirm what the stat already said"
        );
    }

    #[test]
    fn a_named_file_is_not_given_a_second_extension() {
        assert_eq!(suffixes_for("code.cmd"), vec![String::new()]);
    }

    #[test]
    fn a_bare_name_is_tried_with_every_spelling_pathext_lists() {
        if !cfg!(windows) {
            return;
        }
        let suffixes = suffixes_for("pwsh");
        assert!(suffixes.len() > 1, "{suffixes:?}");
        assert!(suffixes.iter().all(|s| s.starts_with('.')), "{suffixes:?}");
    }

    // The point of the gate is a subprocess that never runs, so this counts the spawns:
    // a `cmd.exe` round trip measured 107-167 ms on this machine, which is a fact about
    // the machine rather than a bound the rest of the suite leaves room under, and a bound
    // wide enough to survive a loaded suite stops catching the regression at all. Skipped
    // where the alias directory denies us a stat, because there the spawn is correct.
    #[test]
    fn a_name_that_is_nowhere_resolves_to_nothing_without_asking_the_os() {
        let spawns = super::where_spawns();
        assert!(which("no-such-tool-3f9a1c").is_none());
        if super::alias_dir_readable() {
            assert_eq!(
                super::where_spawns() - spawns,
                0,
                "an absent name is being handed to `where.exe` again"
            );
        }
    }
}
