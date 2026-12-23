//! Reading a project's worktrees out of git — ported from the Electron main process
//! at the Tauri cutover.
//!
//! One discovery: still `git.exe`, run as a child process. The original's comment
//! is worth keeping — **do not parse `.git` by hand.** Worktrees, submodules,
//! `commondir`, packed refs, `core.worktree` and the `gitdir:` file format are five
//! ways to be subtly wrong, and git is already installed on every machine that can
//! answer this question at all.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::types::{GitError, Worktree};
use crate::which::{first_existing, local_app_data, program_files, program_files_x86, which};

/// `git worktree list` should be instant; anything slower means trouble.
const PROBE_TIMEOUT_MS: u64 = 5000;

/// `CREATE_NO_WINDOW` — a console must not flash for every probe.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Absolute path to git.
///
/// An app started from Explorer or the Start Menu does not inherit a dev shell's
/// PATH, so spawning `git` by name can fail on a machine where git is plainly
/// installed. Resolve it explicitly, with an escape hatch via `MT_GIT` for unusual
/// installs.
fn git_bin() -> String {
    if let Ok(explicit) = std::env::var("MT_GIT") {
        if !explicit.trim().is_empty() {
            return explicit;
        }
    }
    which("git.exe")
        .or_else(|| which("git"))
        .or_else(|| {
            let mut candidates = vec![
                program_files()
                    .join("Git")
                    .join("cmd")
                    .join("git.exe")
                    .to_string_lossy()
                    .into_owned(),
                program_files_x86()
                    .join("Git")
                    .join("cmd")
                    .join("git.exe")
                    .to_string_lossy()
                    .into_owned(),
            ];
            if let Some(local) = local_app_data() {
                candidates.push(
                    local
                        .join("Programs")
                        .join("Git")
                        .join("cmd")
                        .join("git.exe")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            first_existing(&candidates)
        })
        // Falling back to the bare name keeps git working when it is on PATH but
        // nothing else resolved; the spawn surfaces a not-found if it truly is
        // missing.
        .unwrap_or_else(|| "git".to_string())
}

/// Why a git invocation did not produce output.
#[derive(Debug)]
struct GitFailure {
    /// The exit code when git ran and failed.
    code: Option<i32>,
    /// Our own timeout fired — we learned nothing about the repo.
    timed_out: bool,
}

/// Map a failure onto the two states the UI can honestly show.
fn classify(failure: &GitFailure) -> GitError {
    // Our own timeout fired — we learned nothing about the repo.
    if failure.timed_out {
        return GitError::Failed;
    }
    // git's "not a git repository" (and "dubious ownership") both exit 128.
    if failure.code == Some(128) {
        return GitError::NoRepo;
    }
    // Not found (git missing), too much output, a permission error — anything else.
    GitError::Failed
}

/// Run git and collect its stdout, killing it if it overruns `timeout_ms`.
///
/// `std::process::Command` has no timeout, so this polls `try_wait`. Polling rather
/// than a watchdog thread because the loop has to own the `Child` to kill it, and a
/// thread that killed it from outside would race the normal exit either way.
fn run_git(args: &[&str], cwd: &str, timeout_ms: u64) -> Result<String, GitFailure> {
    let mut command = Command::new(git_bin());
    command.args(args).current_dir(cwd);
    run_command(command, timeout_ms)
}

fn run_command(mut command: Command, timeout_ms: u64) -> Result<String, GitFailure> {
    use std::io::Read;
    use std::sync::mpsc;

    command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => {
            return Err(GitFailure {
                code: None,
                timed_out: false,
            })
        }
    };

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let stdout = child.stdout.take().ok_or(GitFailure {
        code: None,
        timed_out: false,
    })?;
    let (sender, output) = mpsc::channel();
    if std::thread::Builder::new()
        .name("git-output".into())
        .spawn(move || {
            let mut text = String::new();
            let result = stdout.take(8 * 1024 * 1024 + 1).read_to_string(&mut text);
            let result = result.map(|_| text).and_then(|text| {
                if text.len() > 8 * 1024 * 1024 {
                    Err(std::io::Error::other("git output exceeds 8 MiB"))
                } else {
                    Ok(text)
                }
            });
            let _ = sender.send(result);
        })
        .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitFailure {
            code: None,
            timed_out: false,
        });
    }
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return match output
                        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(Ok(text)) => Ok(text),
                        Err(mpsc::RecvTimeoutError::Timeout) => Err(GitFailure {
                            code: None,
                            timed_out: true,
                        }),
                        _ => Err(GitFailure {
                            code: None,
                            timed_out: false,
                        }),
                    };
                }
                return Err(GitFailure {
                    code: status.code(),
                    timed_out: false,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(GitFailure {
                        code: None,
                        timed_out: true,
                    });
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(GitFailure {
                    code: None,
                    timed_out: false,
                });
            }
        }
    }
}

/// True for a path that is git's own storage rather than a working tree.
///
/// `git worktree list --porcelain` emits the *gitdir* for a submodule working
/// directory (`…/super/.git/modules/sub`), not the checked-out folder. Using that as
/// a terminal cwd drops the shell inside `.git/modules/`, which looks plausible but
/// is wrong.
fn is_git_internal_path(p: &str) -> bool {
    let lower = p.to_lowercase().replace('/', "\\");
    lower.contains("\\.git\\") || lower.ends_with("\\.git")
}

/// `path.normalize` for the shapes git emits: git always writes forward slashes,
/// even on Windows, and the app displays and compares these against real paths.
fn normalize(p: &str) -> String {
    let mut out = String::with_capacity(p.len());
    let mut last_sep = false;
    for ch in p.chars() {
        if ch == '/' || ch == '\\' {
            if !last_sep {
                out.push('\\');
            }
            last_sep = true;
        } else {
            out.push(ch);
            last_sep = false;
        }
    }
    out
}

struct ParsedWorktrees {
    worktrees: Vec<Worktree>,
    saw_bare: bool,
}

/// Parse `git worktree list --porcelain`.
///
/// Blocks are separated by blank lines:
///
/// ```text
/// worktree G:/repo
/// HEAD 1a2b3c...
/// branch refs/heads/master
///
/// worktree G:/repo-wt
/// HEAD 4d5e6f...
/// detached
/// ```
///
/// The main worktree is always listed first, which is what marks it primary — but
/// note that primary is assigned by *emitted* order, so a block we skip (bare,
/// prunable) must not consume the primary slot.
fn parse_worktrees(porcelain: &str) -> ParsedWorktrees {
    let mut worktrees: Vec<Worktree> = Vec::new();
    let mut saw_bare = false;

    let blocks: Vec<String> = porcelain
        .replace("\r\n", "\n")
        .split("\n\n")
        .map(str::to_string)
        .collect();

    for block in &blocks {
        if block.trim().is_empty() {
            continue;
        }

        let mut wt_path: Option<String> = None;
        let mut head = String::new();
        let mut branch = String::new();
        let mut detached = false;
        let mut bare = false;
        let mut prunable = false;

        for line in block.split('\n') {
            // `worktree <path>` is the only key with a space in the value we care
            // about, and paths may themselves contain spaces — so slice, don't split.
            if let Some(rest) = line.strip_prefix("worktree ") {
                wt_path = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("HEAD ") {
                head = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("branch ") {
                branch = rest.trim().to_string();
            } else if line.trim() == "detached" {
                detached = true;
            } else if line.trim() == "bare" {
                bare = true;
            } else if line.trim().starts_with("prunable") {
                prunable = true;
            }
        }

        if bare {
            saw_bare = true;
            continue;
        }
        // A prunable worktree's directory is gone; a row for it would be dead.
        let Some(path) = wt_path else { continue };
        if prunable {
            continue;
        }

        let name = branch
            .strip_prefix("refs/heads/")
            .unwrap_or(&branch)
            .to_string();
        let label = if !name.is_empty() {
            name
        } else if detached {
            let short: String = head.chars().take(7).collect();
            format!("(detached {short})")
        } else {
            "(unknown)".to_string()
        };

        worktrees.push(Worktree {
            path: normalize(&path),
            branch: label,
            // Assigned by EMITTED order, so a skipped block above never took the
            // primary slot.
            is_primary: worktrees.is_empty(),
        });
    }

    ParsedWorktrees {
        worktrees,
        saw_bare,
    }
}

/// What a project's git probe found.
pub struct ProjectGitInfo {
    pub git_ok: bool,
    pub git_error: Option<GitError>,
    pub worktrees: Vec<Worktree>,
}

/// One `git worktree list`, and nothing else.
///
/// There used to be a second, much slower half beside this — a `git status` per
/// worktree to fill the sidebar's dirty dots. The dots went and the probes stayed,
/// and each one could burn its whole timeout on a cold or network-backed repo. A
/// caller that paints a UI wants these rows and has no use for the rest.
pub fn read_project_git_structure(project_path: &str) -> ProjectGitInfo {
    let porcelain = match run_git(
        &["worktree", "list", "--porcelain"],
        project_path,
        PROBE_TIMEOUT_MS,
    ) {
        Ok(out) => out,
        Err(failure) => {
            // Distinguish "git says this is not a repo" from "git could not answer".
            return ProjectGitInfo {
                git_ok: false,
                git_error: Some(classify(&failure)),
                worktrees: Vec::new(),
            };
        }
    };

    let ParsedWorktrees {
        mut worktrees,
        saw_bare,
    } = parse_worktrees(&porcelain);

    // A bare repo parses to zero worktrees but IS a repo — reporting it as
    // "not a git repo" would be wrong, and its terminals still work.
    if worktrees.is_empty() {
        return if saw_bare {
            ProjectGitInfo {
                git_ok: true,
                git_error: None,
                worktrees: Vec::new(),
            }
        } else {
            ProjectGitInfo {
                git_ok: false,
                git_error: Some(GitError::NoRepo),
                worktrees: Vec::new(),
            }
        };
    }

    // Reconcile submodule gitdirs against the real working tree that git reports.
    if worktrees.iter().any(|w| is_git_internal_path(&w.path)) {
        if let Ok(top) = run_git(
            &["rev-parse", "--show-toplevel"],
            project_path,
            PROBE_TIMEOUT_MS,
        ) {
            let top = top.trim();
            if !top.is_empty() {
                let top = normalize(top);
                for w in worktrees.iter_mut() {
                    if is_git_internal_path(&w.path) {
                        w.path = top.clone();
                    }
                }
            }
        }
        // On failure, leave the path as git reported it rather than dropping the row.
    }

    ProjectGitInfo {
        git_ok: true,
        git_error: None,
        worktrees,
    }
}

#[cfg(test)]
mod tests {
    use super::{is_git_internal_path, normalize, parse_worktrees, run_command, Command};

    #[test]
    fn a_porcelain_list_parses_with_the_main_worktree_first() {
        let porcelain = "worktree G:/repo\nHEAD 1a2b3c4d5e6f\nbranch refs/heads/master\n\n\
                         worktree G:/repo-wt\nHEAD 4d5e6f7a8b9c\ndetached\n\n";
        let parsed = parse_worktrees(porcelain);
        assert_eq!(parsed.worktrees.len(), 2);
        assert_eq!(parsed.worktrees[0].path, "G:\\repo");
        assert_eq!(parsed.worktrees[0].branch, "master");
        assert!(parsed.worktrees[0].is_primary);
        assert_eq!(parsed.worktrees[1].branch, "(detached 4d5e6f7)");
        assert!(!parsed.worktrees[1].is_primary);
    }

    #[test]
    fn a_skipped_block_does_not_take_the_primary_slot() {
        // The bare repo is listed first, so without the `continue` the real
        // worktree would come back as secondary.
        let porcelain = "worktree G:/bare\nbare\n\nworktree G:/repo\nbranch refs/heads/main\n";
        let parsed = parse_worktrees(porcelain);
        assert!(parsed.saw_bare);
        assert_eq!(parsed.worktrees.len(), 1);
        assert!(parsed.worktrees[0].is_primary);
    }

    #[test]
    fn a_prunable_worktree_is_dropped() {
        let porcelain = "worktree G:/repo\nbranch refs/heads/main\n\n\
                         worktree G:/gone\nbranch refs/heads/dead\nprunable gitdir file points to non-existent location\n";
        let parsed = parse_worktrees(porcelain);
        assert_eq!(parsed.worktrees.len(), 1);
        assert_eq!(parsed.worktrees[0].branch, "main");
    }

    #[test]
    fn submodule_gitdirs_are_recognised() {
        assert!(is_git_internal_path("G:/super/.git/modules/sub"));
        assert!(is_git_internal_path("G:\\super\\.git"));
        assert!(!is_git_internal_path("G:/repo/.github/workflows"));
        assert!(!is_git_internal_path("G:/repo"));
    }

    #[test]
    fn normalize_converts_git_slashes_to_windows_ones() {
        assert_eq!(normalize("G:/repo"), "G:\\repo");
        assert_eq!(normalize("G:/a//b"), "G:\\a\\b");
    }

    #[test]
    fn git_output_larger_than_a_pipe_buffer_is_drained_while_running() {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Write(('x' * 262144))",
        ]);
        let output =
            run_command(command, 10_000).unwrap_or_else(|_| panic!("output collection failed"));
        assert_eq!(output.len(), 262144);
    }

    #[test]
    fn a_command_that_never_finishes_still_times_out() {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        let failure = run_command(command, 100).expect_err("the command must time out");
        assert!(failure.timed_out);
    }
}
