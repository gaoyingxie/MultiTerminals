//! "Hand this folder to something else" — ported from the Electron main process at
//! the Tauri cutover.
//!
//! The project menu's second level is one row per program installed here. This module
//! is the whole of that feature on the main side: what is installed, and how to start
//! it on a directory.
//!
//! Detection follows the same rule as the shell and agent pickers (`shell.rs`,
//! `agents.rs`): a short list of known programs, each asked for by name, and only the
//! ones actually present are offered. Scanning the registry for "something that opens
//! folders" is not a question with a trustworthy answer, and a menu row that starts
//! nothing is worse than a missing row.
//!
//! Windows only, like `shell.rs` and for the same reason: the app is Windows-only end
//! to end and `docs/tauri-migration.md` §13 records that as an accepted assumption. The
//! TypeScript kept a `POSIX_OPENERS` table beside the Windows one; it is deliberately
//! not ported, because nothing in this build can reach a POSIX desktop.

use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::shell::{git_bash_paths, shell_args};
use crate::types::{OpenerOption, PathStat};
use crate::which::{
    first_existing, local_app_data, preferred_source, program_files, program_files_x86, which,
};

/// `CREATE_NO_WINDOW`: a console program run with no console window of its own.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `DETACHED_PROCESS`: the child gets no console at all — not ours, not a new one.
#[cfg(windows)]
const DETACHED_PROCESS: u32 = 0x0000_0008;

/// A position inside a file, as `:line:col` in terminal output.
///
/// Both halves are optional and independent: `a.ts:12` has a line and no column, and
/// neither is the same thing as "line 0".
struct FilePosition {
    line: Option<i64>,
    column: Option<i64>,
}

/// How the program is started.
///
/// `Window` — a GUI binary (Explorer, VS Code, the JetBrains launchers). Detached, no
/// console, no inherited stdio: exactly what those want.
///
/// `Console` — a console program that has to be given a console of its OWN. Git Bash
/// is the one: spawned detached out of the app it has no console to attach to and
/// would exit immediately, so it goes through `cmd /c start`, which is the only way to
/// ask Windows for a fresh console window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Window,
    Console,
}

/// One program the project menu can hand a folder to, with how to find and start it.
struct Candidate {
    /// Stable id. The renderer sends it back, and it is the allowlist key.
    id: &'static str,
    /// Menu label.
    label: &'static str,
    /// Executable names to look for on PATH, best first.
    exe_names: &'static [&'static str],
    /// Installer locations, for a build that puts nothing on PATH.
    ///
    /// A function, not an array: these list directories and stat files, and there is no
    /// reason to do any of that at import time (same rule as `shell.rs`).
    well_known: Option<fn() -> Vec<String>>,
    /// Ask `well_known` BEFORE PATH, because PATH's answer is the wrong build of the
    /// same program. See `preferred_source`, and `git_bash_paths` for the one case.
    installer_first: bool,
    /// The arguments that hand it `dir` (plus the resolved exe, for a shell).
    args: fn(dir: &str, exe: &str) -> Vec<String>,
    /// The arguments that open a FILE, or `None` when it cannot.
    ///
    /// A separate member rather than a flag on `args`, because the two are not the same
    /// command with a different last word: the editors take a `file:line:col` suffix or
    /// a pair of `--line/--column` flags, and the file manager takes neither a line nor
    /// a column at all. `None` is what makes "open in …" disappear for programs that
    /// would silently open nothing.
    file_args: Option<fn(file: &str, at: FilePosition) -> Vec<String>>,
    /// The arguments that show a file in this program's own list, selected.
    ///
    /// File Explorer is the only one, and its `/select,` form is a real capability
    /// rather than a preference — "open the folder that contains this" is a different
    /// request from "open this", and dragging the user out to a folder root would
    /// answer neither.
    reveal_args: Option<fn(file: &str) -> Vec<String>>,
    mode: Mode,
}

/// Per-user and machine-wide install roots on Windows, in the order this module
/// prefers them: a per-user install wins, because a user who put an app in their own
/// profile did so to get that copy rather than the machine-wide one.
fn program_dirs() -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    if let Some(local) = local_app_data() {
        dirs.push(join(&local.to_string_lossy(), "Programs"));
    }
    dirs.push(program_files().to_string_lossy().into_owned());
    dirs.push(program_files_x86().to_string_lossy().into_owned());
    dirs
}

/// `path.join`, for the places a path is assembled out of parts.
fn join(base: &str, part: &str) -> String {
    Path::new(base).join(part).to_string_lossy().into_owned()
}

/// `path.join(base, ...parts)`.
fn join_all(base: &str, parts: &[&str]) -> String {
    let mut out = base.to_string();
    for part in parts {
        out = join(&out, part);
    }
    out
}

/// Directory entries, or none: a missing `Programs` folder is not an error.
fn read_names(dir: &str) -> Vec<String> {
    match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Does one directory entry match one glob segment?
///
/// The TypeScript built a regex per segment: `^` + the segment with `[^\\/]*` for each
/// `*` + `$`, case insensitively. Only two shapes occur — a whole segment (`*`) and a
/// prefix (`PyCharm*`, `IDEA-*`) — and both are the one split below: the head has to be
/// a prefix of the name, the tail a suffix, and anything at all may sit between them
/// (`[^\\/]*` cannot cross a separator, and a directory entry name has none). No pattern
/// here has a second `*`, which would need the general case.
fn segment_matches(pattern: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    let pattern = pattern.to_lowercase();

    match pattern.split_once('*') {
        None => name == pattern,
        Some((head, tail)) => {
            name.len() >= head.len() + tail.len() && name.starts_with(head) && name.ends_with(tail)
        }
    }
}

/// Expand a path containing `*` segments against the real filesystem.
///
/// Only the two shapes this file needs: a whole segment (`*`) and a prefix (`PyCharm*`,
/// `IDEA-*`). All of them exist because install paths carry version numbers —
/// `C:\Program Files\JetBrains\PyCharm 2024.1\bin` — and a glob dependency for that is
/// not worth it.
///
/// Nothing is stat'd here; the caller runs the result through `first_existing`.
fn expand(pattern: &str) -> Vec<String> {
    // `path.parse(pattern).root` and then `split(sep).filter(Boolean)`, with the root
    // cut off by the OS's own path parser rather than by hand here — that is what makes
    // a UNC `%ProgramFiles%` work without a second special case.
    let mut root = String::new();
    let mut parts: Vec<String> = Vec::new();
    for component in Path::new(pattern).components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                root.push_str(&component.as_os_str().to_string_lossy());
            }
            other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
        }
    }

    let mut dirs: Vec<String> = vec![root];
    for part in parts {
        let mut next: Vec<String> = Vec::new();
        for dir in &dirs {
            if !part.contains('*') {
                next.push(join(dir, &part));
                continue;
            }
            for entry in read_names(dir) {
                if segment_matches(&part, &entry) {
                    next.push(join(dir, &entry));
                }
            }
        }
        dirs = next;
    }
    dirs
}

/// `expand()` over several roots — `%LOCALAPPDATA%\Programs`, `%ProgramFiles`, …
fn expand_roots(roots: &[String], parts: &[&str]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for root in roots {
        found.extend(expand(&join_all(root, parts)));
    }
    found
}

/// Where a JetBrains-style install hides, for one product and its launcher.
///
/// Three layouts, all with a version or build number in the path, which is why they are
/// globs:
///
///   1. `%LOCALAPPDATA%\Programs\<product>[ <edition>]\bin\<exe>` — the standalone installer
///   2. `%ProgramFiles%\JetBrains\<product> <version>\bin\<exe>`   — machine-wide
///   3. `%LOCALAPPDATA%\JetBrains\Toolbox\apps\<tool>\ch-*\<build>\bin\<exe>` — Toolbox
fn jet_brains_paths(products: &[&str], tool: &str, exe: &str) -> Vec<String> {
    let roots = program_dirs();
    let mut found: Vec<String> = Vec::new();

    for product in products {
        let product_glob = format!("{product}*");
        found.extend(expand_roots(&roots, &[product_glob.as_str(), "bin", exe]));
        found.extend(expand_roots(
            &roots,
            &["JetBrains", product_glob.as_str(), "bin", exe],
        ));
    }

    // Toolbox is the layout whose directory is named after the tool rather than the
    // product, and the build under `ch-*` is a number that changes with every update.
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    if !local.trim().is_empty() {
        let pattern = join_all(
            &local,
            &[
                "JetBrains",
                "Toolbox",
                "apps",
                tool,
                "ch-*",
                "*",
                "bin",
                exe,
            ],
        );
        found.extend(expand(&pattern));
    }
    found
}

/// `%SystemRoot%\explorer.exe`. Always present, but asking is cheaper than assuming.
fn explorer_paths() -> Vec<String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    vec![join(&root, "explorer.exe")]
}

fn vscode_paths() -> Vec<String> {
    expand_roots(&program_dirs(), &["Microsoft VS Code", "Code.exe"])
}

fn cursor_paths() -> Vec<String> {
    expand_roots(&program_dirs(), &["cursor", "Cursor.exe"])
}

fn intellij_paths() -> Vec<String> {
    jet_brains_paths(&["IntelliJ IDEA"], "IDEA-*", "idea64.exe")
}

fn pycharm_paths() -> Vec<String> {
    jet_brains_paths(&["PyCharm"], "PyCharm*", "pycharm64.exe")
}

fn webstorm_paths() -> Vec<String> {
    jet_brains_paths(&["WebStorm"], "WebStorm*", "webstorm64.exe")
}

fn rider_paths() -> Vec<String> {
    jet_brains_paths(&["Rider"], "Rider*", "rider64.exe")
}

/// Android Studio's own probe, which is not the JetBrains shape. See the candidate.
fn android_studio_paths() -> Vec<String> {
    let mut found = expand_roots(
        &program_dirs(),
        &["Android", "Android Studio*", "bin", "studio64.exe"],
    );
    found.extend(jet_brains_paths(
        &["Android Studio"],
        "AndroidStudio*",
        "studio64.exe",
    ));
    found
}

/// The one argument every opener here takes for a folder: the folder.
fn dir_arg(dir: &str, _exe: &str) -> Vec<String> {
    vec![dir.to_string()]
}

/// Git Bash takes the args its own shell entry spawns with, not the folder.
fn git_bash_arg(_dir: &str, exe: &str) -> Vec<String> {
    shell_args(exe)
}

/// `file:12:5` — the single `-g` argument the VS Code family takes.
///
/// One argument, not three: the position is part of the path string, and passing
/// `-g file 12 5` would open two files that do not exist.
fn goto_arg(file: &str, at: FilePosition) -> String {
    match at.line {
        None => file.to_string(),
        Some(line) => match at.column {
            None => format!("{file}:{line}"),
            Some(column) => format!("{file}:{line}:{column}"),
        },
    }
}

/// `-g file:12:5`, as the pair of arguments it is.
fn goto_file_args(file: &str, at: FilePosition) -> Vec<String> {
    vec!["-g".to_string(), goto_arg(file, at)]
}

/// `--line 12 --column 5 <file>` — how the JetBrains launchers are told a position.
fn jet_brains_file_args(file: &str, at: FilePosition) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if let Some(line) = at.line {
        args.push("--line".to_string());
        args.push(line.to_string());
    }
    if let Some(column) = at.column {
        args.push("--column".to_string());
        args.push(column.to_string());
    }
    args.push(file.to_string());
    args
}

/// Explorer's "show this file, selected" argument.
///
/// The path goes in with NATIVE separators, the only place in this app that does.
/// Everything upstream speaks `/` (the renderer resolves links platform-neutrally —
/// `src/shared/file-links.ts` composes `C:/Users/alice/projects/…`), and after a `/select,` with a
/// forward-slash path Explorer does not navigate at all: it opens its default location
/// (Desktop / Quick access) and still exits successfully, so nothing on this side can
/// tell it went wrong. Measured 2026-11-24 on Windows 11: the same file is selected with
/// `C:\Users\alice\projects\…` and lands on the Desktop with `C:/Users/alice/projects/…`.
fn explorer_reveal_args(file: &str) -> Vec<String> {
    vec![format!("/select,{}", file.replace('/', "\\"))]
}

/// Candidates in menu order: the file manager, then editors (VS Code and its forks,
/// then the IntelliJ-based family), then the one program that opens a console rather
/// than a window. Only the ones installed are offered, so the order matters most on a
/// machine that has several.
fn windows_openers() -> Vec<Candidate> {
    vec![
        Candidate {
            id: "explorer",
            label: "File Explorer",
            exe_names: &["explorer.exe"],
            // Always present, but asking is cheaper than assuming.
            well_known: Some(explorer_paths),
            installer_first: false,
            args: dir_arg,
            file_args: None,
            // `/select,` with no space: explorer reads everything after the comma as the
            // path, so a space there selects a file named " <path>" and opens nothing.
            reveal_args: Some(explorer_reveal_args),
            mode: Mode::Window,
        },
        Candidate {
            id: "vscode",
            label: "VS Code",
            // PATH carries the `code.cmd` shim (`<install>\bin`), never the exe itself.
            exe_names: &["code", "code.cmd"],
            well_known: Some(vscode_paths),
            installer_first: false,
            args: dir_arg,
            file_args: Some(goto_file_args),
            reveal_args: None,
            mode: Mode::Window,
        },
        Candidate {
            id: "cursor",
            label: "Cursor",
            exe_names: &["cursor", "cursor.cmd"],
            well_known: Some(cursor_paths),
            installer_first: false,
            args: dir_arg,
            file_args: Some(goto_file_args),
            reveal_args: None,
            mode: Mode::Window,
        },
        Candidate {
            id: "intellij",
            label: "IntelliJ IDEA",
            exe_names: &["idea64.exe"],
            well_known: Some(intellij_paths),
            installer_first: false,
            args: dir_arg,
            file_args: Some(jet_brains_file_args),
            reveal_args: None,
            mode: Mode::Window,
        },
        Candidate {
            id: "pycharm",
            label: "PyCharm",
            exe_names: &["pycharm64.exe"],
            well_known: Some(pycharm_paths),
            installer_first: false,
            args: dir_arg,
            file_args: Some(jet_brains_file_args),
            reveal_args: None,
            mode: Mode::Window,
        },
        Candidate {
            // Installed to %ProgramFiles%\Android\Android Studio — note the extra
            // `Android` level, which measured on this machine is the ONLY place it is
            // (the JetBrains-shaped path does not apply, and `studio64.exe` is not on
            // PATH), so a rule without it silently loses the row.
            id: "android-studio",
            label: "Android Studio",
            exe_names: &["studio64.exe"],
            well_known: Some(android_studio_paths),
            installer_first: false,
            args: dir_arg,
            file_args: Some(jet_brains_file_args),
            reveal_args: None,
            mode: Mode::Window,
        },
        Candidate {
            id: "webstorm",
            label: "WebStorm",
            exe_names: &["webstorm64.exe"],
            well_known: Some(webstorm_paths),
            installer_first: false,
            args: dir_arg,
            file_args: Some(jet_brains_file_args),
            reveal_args: None,
            mode: Mode::Window,
        },
        Candidate {
            id: "rider",
            label: "Rider",
            exe_names: &["rider64.exe"],
            well_known: Some(rider_paths),
            installer_first: false,
            args: dir_arg,
            file_args: Some(jet_brains_file_args),
            reveal_args: None,
            mode: Mode::Window,
        },
        Candidate {
            id: "git-bash",
            label: "Git Bash",
            // `bash.exe` is often not on PATH at all (see `git_bash_paths`), so this is
            // mostly the well-known-locations probe — and where it IS on PATH, that
            // answer can be the raw MSYS binary rather than the launcher, which is what
            // `installer_first` is for. Same args `list_shells()` spawns with.
            exe_names: &["bash.exe"],
            well_known: Some(git_bash_paths),
            installer_first: true,
            args: git_bash_arg,
            file_args: None,
            reveal_args: None,
            mode: Mode::Console,
        },
    ]
}

// The `POSIX_OPENERS` table that stood here in the TypeScript is not ported: this build
// is Windows-only end to end (see the module doc), so nothing could reach it.

/// A candidate that was found, with the executable it resolved to.
struct Resolved {
    id: String,
    label: String,
    /// True when this program can open a file as well as a folder.
    files: bool,
    exe: String,
    args: fn(dir: &str, exe: &str) -> Vec<String>,
    file_args: Option<fn(file: &str, at: FilePosition) -> Vec<String>>,
    reveal_args: Option<fn(file: &str) -> Vec<String>>,
    mode: Mode,
}

/// Resolved once per process, like `which()`'s own cache — and for the same reason this
/// is not re-probed on every right-click: `open_with` validates its argument against
/// this list, and "the menu did not offer that" is a fact that must not cost a
/// filesystem sweep to establish. All three callers below ask, and one sweep globs
/// `%ProgramFiles%` and `%LOCALAPPDATA%\Programs` several times over.
///
/// The candidates are resolved **at the same time**, and that is what keeps the boot
/// payload quick: a candidate that is not installed costs one `cmd /c where` subprocess
/// (measured 107-167 ms) and most machines are missing most of these editors, so the
/// serial version was ~1.3 s of pure `cmd.exe` cold starts. `which()` drops its cache
/// lock before it probes, so these run genuinely in parallel. Order is the table's, not
/// the completion order — the joins happen in table order.
fn resolved() -> &'static [Resolved] {
    static CACHE: OnceLock<Vec<Resolved>> = OnceLock::new();

    CACHE.get_or_init(|| {
        let candidates = windows_openers();
        std::thread::scope(|scope| {
            let pending: Vec<_> = candidates
                .iter()
                .map(|candidate| (candidate, scope.spawn(|| resolve_exe(candidate))))
                .collect();
            pending
                .into_iter()
                .filter_map(|(candidate, handle)| {
                    let exe = match handle.join() {
                        Ok(Some(exe)) => exe,
                        Ok(None) => return None,
                        Err(_) => {
                            crate::log::log("openers", "opener probe thread panicked", Some(candidate.id));
                            return None;
                        }
                    };
                    Some(Resolved {
                        id: candidate.id.to_string(),
                        label: candidate.label.to_string(),
                        files: candidate.file_args.is_some(),
                        exe,
                        args: candidate.args,
                        file_args: candidate.file_args,
                        reveal_args: candidate.reveal_args,
                        mode: candidate.mode,
                    })
                })
                .collect()
        })
    })
}

/// The real executable behind a `.cmd`/`.bat` shim, or `None` when there is none.
///
/// Node refuses to spawn a batch file without a shell (the Windows command-injection
/// fix, CVE-2024-27980), and letting `cmd.exe` do it would put the user's folder path
/// through cmd's own quoting and `%VAR%` expansion. The shims that matter here sit one
/// directory below the program they start (`…\Microsoft VS Code\bin\code.cmd` →
/// `…\Microsoft VS Code\Code.exe`), so the shim is resolved to its exe instead of being
/// executed.
///
/// The Node half of that reasoning is history — `std::process::Command` is not refusing
/// anything — but the reason not to hand a batch file the user's folder path is not: it
/// is the same folder path, on the same Windows, with the same cmd quoting and `%VAR%`
/// expansion waiting behind it.
fn shim_to_exe(found: &str) -> Option<String> {
    let Some(base) = batch_base(found) else {
        return Some(found.to_string());
    };

    let dir = parent_dir(found);
    let parent = parent_dir(&dir);

    first_existing(&[
        join(&parent, &format!("{base}.exe")),
        join(&dir, &format!("{base}.exe")),
        join(&dir, &format!("{base}64.exe")),
    ])
}

/// The file name without a `.cmd`/`.bat` suffix, or `None` when it has none.
///
/// Only that suffix, the way `/\.(cmd|bat)$/i` matched it: `foo.bar.cmd` keeps its
/// `.bar`.
fn batch_base(p: &str) -> Option<String> {
    let name = file_name(p);
    let lower = name.to_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        Some(name[..name.len() - 4].to_string())
    } else {
        None
    }
}

/// `path.basename`.
fn file_name(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string())
}

/// `path.dirname`, whose answer for a root is that root itself and for a bare file name
/// is `""` — `Path::parent` answers `None` for both.
fn parent_dir(p: &str) -> String {
    match Path::new(p).parent() {
        Some(parent) => parent.to_string_lossy().into_owned(),
        None => p.to_string(),
    }
}

/// The exe to start for one candidate, or `None` when it is not installed.
fn resolve_exe(candidate: &Candidate) -> Option<String> {
    // PATH first, each name with a `.cmd`/`.bat` shim resolved to the exe beside it;
    // then the installer locations this program is known to hide in. Which of the two
    // wins is `preferred_source`'s call, and the Git Bash row is the one where PATH must
    // lose.
    let on_path = || {
        for name in candidate.exe_names {
            let Some(hit) = which(name) else { continue };
            if let Some(exe) = shim_to_exe(&hit) {
                return Some(exe);
            }
        }
        None
    };

    let install_locations =
        || first_existing(&candidate.well_known.map(|f| f()).unwrap_or_default());

    preferred_source(on_path, install_locations, candidate.installer_first)
}

/// Every opener installed on this machine, in menu order.
pub fn list_openers() -> Vec<OpenerOption> {
    resolved()
        .iter()
        .map(|opener| OpenerOption {
            id: opener.id.clone(),
            label: opener.label.clone(),
            files: opener.files,
        })
        .collect()
}

/// What is at a path, or `None` when nothing is.
///
/// The asynchronous twin the TypeScript also carried (`statPathAsync`, for the hover
/// probe that runs on mouse movement) is deliberately not ported: which side of the seam
/// a potentially-blocking stat belongs on is the command layer's decision, and it is the
/// one that can make the call async.
pub fn stat_path(p: &str) -> Option<PathStat> {
    std::fs::metadata(p).ok().map(|meta| PathStat {
        is_directory: meta.is_dir(),
    })
}

/// True for a path that is on disk and is a directory.
fn is_directory(p: &str) -> bool {
    stat_path(p).map(|stat| stat.is_directory).unwrap_or(false)
}

/// Start `opener` on `args`, with `cwd` as its working directory.
///
/// Never waits, and never blocks: it is called from a menu click, which cannot wait on a
/// program that has not started yet, and the child outlives this call by design.
fn launch(opener: &Resolved, args: &[String], cwd: &str) {
    // Headless test runs (`MT_HEADLESS=1`) keep windows off the user's screen;
    // spawning an external editor or file manager here would pop VS Code / Explorer
    // on top of their work even though the app window itself is hidden.
    if std::env::var("MT_HEADLESS")
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        crate::log::log(
            "openers",
            "MT_HEADLESS=1: skipped spawning opener",
            Some(&opener.id),
        );
        return;
    }

    let mut command = match opener.mode {
        Mode::Console => {
            // The interpreter comes from `%ComSpec%` (the literal is the TypeScript's own
            // fallback), and the arguments are the ones `start` needs:
            //
            //   * `/d` — skip AutoRun, so a registry entry of the user's cannot change
            //     what happens between here and the program.
            //   * `/s` — take the rest of the line verbatim rather than trying to
            //     re-quote it.
            //   * `start`'s first quoted argument is the window's TITLE, so an empty one
            //     has to be there — without it the exe path would be taken as the title
            //     and no window would open at all.
            let shell = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string());
            let mut command = Command::new(shell);
            command.args(["/d", "/s", "/c", "start", "", opener.exe.as_str()]);
            command
        }
        // The target is the argument AND the working directory: a program that ignores
        // the argument (a launcher, an IDE's first-run wizard) still lands in the right
        // place.
        Mode::Window => Command::new(&opener.exe),
    };

    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // An empty `cwd` is a file name with no folder of its own; leaving the directory
    // unset (the child inherits ours) is the only thing that could mean, and
    // `current_dir("")` would fail the spawn outright.
    if !cwd.is_empty() {
        command.current_dir(cwd);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        // The two modes want different flags, and they are not interchangeable:
        //
        //   * `Mode::Window` — `DETACHED_PROCESS`, which is what Node's `detached: true`
        //     set: the child gets no console from us (a dev build runs under a
        //     terminal's console) and is not in our process group. `CREATE_NO_WINDOW` is
        //     deliberately NOT added — it means nothing to a non-console program, and
        //     Windows ignores it outright when `DETACHED_PROCESS` is also set, so writing
        //     it would only claim a suppression that is not happening.
        //   * `Mode::Console` — `CREATE_NO_WINDOW`, because `cmd.exe` IS a console
        //     program and this is the flag that keeps it from putting a window on screen
        //     for the fraction of a second it lives. The window the user sees is the one
        //     `start` asks Windows for. `DETACHED_PROCESS` is deliberately NOT added
        //     here: Windows ignores `CREATE_NO_WINDOW` when it is set, which would trade
        //     an explicit suppression for whatever cmd does by default.
        command.creation_flags(match opener.mode {
            Mode::Window => DETACHED_PROCESS,
            Mode::Console => CREATE_NO_WINDOW,
        });
    }

    match command.spawn() {
        // Dropped, not waited on — `unref()` in the TypeScript. Letting the handle go
        // does not touch the process; the opener keeps running on its own.
        Ok(child) => drop(child),
        // The TypeScript heard about a failed start from the child's 'error' event; here
        // the spawn reports it directly, and there is nothing left to wait for.
        Err(err) => crate::log::log(
            "openers",
            "could not start",
            Some(&format!("{} {err}", opener.id)),
        ),
    }
}

/// Hand `dir` to the opener with this id.
///
/// False — never a panic — for what it cannot do at all: an id the menu did not offer
/// (same allowlist idea as `is_known_agent_command`, and the renderer is the only
/// caller), or a folder that is no longer on disk. A launch the OS then refuses (the
/// program was uninstalled between boot and this click) is reported afterwards from
/// `launch`'s own error path, because a menu row cannot wait on a process that has not
/// started yet.
pub fn open_with(id: &str, dir: &str) -> bool {
    let Some(opener) = resolved().iter().find(|opener| opener.id == id) else {
        return false;
    };
    if !is_directory(dir) {
        return false;
    }

    launch(opener, &(opener.args)(dir, &opener.exe), dir);
    true
}

/// Open a FILE in the editor with this id, optionally at a position.
///
/// Same allowlist rule as `open_with`, and here it is doing real work: the caller is the
/// terminal, where the id came from a menu row built out of this very list. Accepting an
/// arbitrary id would make the renderer able to name a program to run, which is the one
/// thing this app never lets it do.
///
/// A directory is refused rather than passed on: Explorer would take one happily, but it
/// is not an editor, and a row labelled "Open in VS Code" that opens Explorer would be a
/// lie. The caller offers a folder a different row.
pub fn open_file_with(id: &str, file_path: &str, line: Option<i64>, column: Option<i64>) -> bool {
    let Some(opener) = resolved().iter().find(|opener| opener.id == id) else {
        return false;
    };
    let Some(file_args) = opener.file_args else {
        return false;
    };

    let Some(stat) = stat_path(file_path) else {
        return false;
    };
    if stat.is_directory {
        return false;
    }

    // A file's own folder is the working directory, so a program that ignores the
    // argument still opens somewhere sensible.
    let at = FilePosition { line, column };
    launch(opener, &file_args(file_path, at), &parent_dir(file_path));
    true
}

/// Show `file_path` selected in the file manager.
///
/// False when the path is not there, or when no resolved file manager has a reveal
/// form — a real answer on a desktop whose file manager we could not name, and the
/// reason this file stays free of any plugin import.
pub fn reveal_path(file_path: &str) -> bool {
    if stat_path(file_path).is_none() {
        return false;
    }

    let Some(opener) = resolved()
        .iter()
        .find(|opener| opener.reveal_args.is_some())
    else {
        return false;
    };
    let Some(reveal_args) = opener.reveal_args else {
        return false;
    };

    launch(opener, &reveal_args(file_path), &parent_dir(file_path));
    true
}

#[cfg(test)]
mod tests {
    use super::{
        expand, explorer_reveal_args, goto_arg, goto_file_args, jet_brains_file_args,
        segment_matches, shim_to_exe, windows_openers, FilePosition, Mode,
    };

    /// A scratch directory no other test or run shares.
    fn scratch(name: &str) -> std::path::PathBuf {
        let unique = format!("mt-openers-test-{}-{name}", std::process::id());
        let dir = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn at(line: Option<i64>, column: Option<i64>) -> FilePosition {
        FilePosition { line, column }
    }

    #[test]
    fn a_glob_segment_matches_the_two_shapes_case_insensitively() {
        // A whole segment matches every entry, files included.
        assert!(segment_matches("*", "PyCharm 2024.1"));
        // A prefix, which is how the version number in the path is absorbed.
        assert!(segment_matches("PyCharm*", "pycharm 2024.1"));
        assert!(segment_matches("PyCharm*", "PyCharm"));
        assert!(!segment_matches("PyCharm*", "IDEA-2024.1"));
        // No `*` at all: an ordinary directory name, still case-insensitive.
        assert!(segment_matches("Microsoft VS Code", "microsoft vs code"));
        assert!(!segment_matches(
            "Microsoft VS Code",
            "Microsoft VS Code Insiders"
        ));
        // The prefix is anchored: `[^\\/]*` does not let a match start late.
        assert!(!segment_matches("ch-*", "not-ch-1"));
    }

    #[test]
    fn expand_walks_the_pattern_one_component_at_a_time() {
        let root = scratch("expand");
        for name in ["PyCharm 2024.1", "PyCharm 2023.3"] {
            std::fs::create_dir_all(root.join(name).join("bin")).unwrap();
        }
        std::fs::create_dir_all(root.join("Microsoft VS Code")).unwrap();

        let mut found = expand(&format!("{}\\PyCharm*\\bin", root.display()));
        found.sort();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].ends_with("PyCharm 2023.3\\bin"), "{found:?}");
        assert!(found[1].ends_with("PyCharm 2024.1\\bin"), "{found:?}");

        // A whole-`*` segment matches every entry.
        assert_eq!(expand(&format!("{}\\*", root.display())).len(), 3);

        // A directory that does not exist expands to nothing rather than failing — the
        // caller runs the result through `first_existing` either way.
        assert!(expand(&format!("{}\\JetBrains\\IDEA-*\\bin", root.display())).is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn goto_argument_is_one_string() {
        // No line: the plain path, and no trailing colon.
        assert_eq!(goto_arg("a.ts", at(None, None)), "a.ts");
        // A line and no column, then both — and "line 0" is not a thing we can be given.
        assert_eq!(goto_arg("a.ts", at(Some(12), None)), "a.ts:12");
        assert_eq!(goto_arg("a.ts", at(Some(12), Some(5))), "a.ts:12:5");
        // One argument, not three: `-g file 12 5` would open two files that do not exist.
        assert_eq!(
            goto_file_args("a.ts", at(Some(12), Some(5))),
            vec!["-g", "a.ts:12:5"]
        );

        // The JetBrains family is told the position with flags instead, and a line with
        // no column still gets the file.
        assert_eq!(
            jet_brains_file_args("a.ts", at(Some(12), Some(5))),
            vec!["--line", "12", "--column", "5", "a.ts"]
        );
        assert_eq!(
            jet_brains_file_args("a.ts", at(Some(12), None)),
            vec!["--line", "12", "a.ts"]
        );
        assert_eq!(jet_brains_file_args("a.ts", at(None, None)), vec!["a.ts"]);
    }

    #[test]
    fn explorer_is_told_a_native_path() {
        // The one argument in this file that must be spelled with backslashes: a
        // forward-slash path after `/select,` is silently ignored, and the shell opens
        // its default location instead of the folder.
        assert_eq!(
            explorer_reveal_args("C:/Users/alice/projects/MultiTerminals/src/a.ts"),
            vec![r"/select,C:\Users\alice\projects\MultiTerminals\src\a.ts"]
        );
        // A UNC target keeps its two leading separators.
        assert_eq!(
            explorer_reveal_args("//server/share/a.txt"),
            vec![r"/select,\\server\share\a.txt"]
        );
        // Nothing to quote: `Command` escapes a `"`, and this parser reads that as a
        // field enclosure — the one spelling it must not be handed.
        assert_eq!(
            explorer_reveal_args(r"C:\x\a.ts"),
            vec![r"/select,C:\x\a.ts"]
        );
    }

    #[test]
    fn a_batch_shim_resolves_to_the_exe_beside_or_above_it() {
        let root = scratch("shim");
        let install = root.join("Microsoft VS Code");
        let bin = install.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // One directory above: this is the real `code.cmd` → `Code.exe` case, and it is
        // also where the case-insensitivity is exercised, since the candidate is spelled
        // `code.exe`.
        std::fs::write(install.join("Code.exe"), b"").unwrap();
        std::fs::write(bin.join("code.cmd"), b"").unwrap();
        // Beside it under the `64` name: the rule that catches a launcher shipping
        // `foo.cmd` next to `foo64.exe`.
        std::fs::write(bin.join("studio64.exe"), b"").unwrap();
        std::fs::write(bin.join("studio.bat"), b"").unwrap();
        // A shim with nothing to resolve, in a directory that has nothing above it.
        std::fs::write(bin.join("orphan.cmd"), b"").unwrap();

        let text = |p: std::path::PathBuf| p.to_string_lossy().into_owned();
        // One directory above, and spelled `code.exe` rather than the on-disk
        // `Code.exe`: the answer is the candidate that stat'd true, not the name the
        // filesystem matched it against — the same thing the TypeScript's `firstExisting`
        // answered with, and Windows resolves the case for both.
        assert_eq!(
            shim_to_exe(&text(bin.join("code.cmd"))),
            Some(text(install.join("code.exe")))
        );
        assert_eq!(
            shim_to_exe(&text(bin.join("studio.bat"))),
            Some(text(bin.join("studio64.exe")))
        );
        assert_eq!(shim_to_exe(&text(bin.join("orphan.cmd"))), None);
        // A real exe is returned exactly as it was found.
        let exe = text(install.join("Code.exe"));
        assert_eq!(shim_to_exe(&exe), Some(exe.clone()));
        // And a path with no directory at all is resolved, not rejected.
        assert_eq!(shim_to_exe("nothing-here.cmd"), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_candidate_table_is_the_menu() {
        let candidates = windows_openers();

        let ids: Vec<&str> = candidates.iter().map(|c| c.id).collect();
        assert_eq!(
            ids,
            vec![
                "explorer",
                "vscode",
                "cursor",
                "intellij",
                "pycharm",
                "android-studio",
                "webstorm",
                "rider",
                "git-bash"
            ]
        );

        // Explorer is the only one with a "show it selected" form, and it is the only
        // one that cannot open a file.
        assert_eq!(
            candidates
                .iter()
                .filter(|c| c.reveal_args.is_some())
                .count(),
            1
        );
        assert_eq!(
            candidates.iter().filter(|c| c.file_args.is_none()).count(),
            2
        );

        // Git Bash is the one candidate that must ask the installer locations before
        // PATH, and the one that needs a console of its own.
        let installer_first: Vec<&str> = candidates
            .iter()
            .filter(|c| c.installer_first)
            .map(|c| c.id)
            .collect();
        assert_eq!(installer_first, vec!["git-bash"]);
        let consoles: Vec<&str> = candidates
            .iter()
            .filter(|c| c.mode == Mode::Console)
            .map(|c| c.id)
            .collect();
        assert_eq!(consoles, vec!["git-bash"]);
    }
}
