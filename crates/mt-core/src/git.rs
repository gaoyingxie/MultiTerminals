//! Reading a project's worktrees out of git — ported from the Electron main process
//! at the Tauri cutover.
//!
//! One discovery: still `git.exe`, run as a child process. The original's comment
//! is worth keeping — **do not parse `.git` by hand.** Worktrees, submodules,
//! `commondir`, packed refs, `core.worktree` and the `gitdir:` file format are five
//! ways to be subtly wrong, and git is already installed on every machine that can
//! answer this question at all.

use std::path::Path;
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
pub fn git_bin() -> String {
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

/// Output returned by [`run_git_bounded`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitCommandOutput {
    pub status_code: Option<i32>,
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl GitCommandOutput {
    pub fn stdout_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_lossy(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    pub fn error_detail(&self, action: &str) -> String {
        let stderr = self.stderr_lossy();
        if !stderr.trim().is_empty() {
            return stderr.trim().to_string();
        }
        let stdout = self.stdout_lossy();
        if !stdout.trim().is_empty() {
            return stdout.trim().to_string();
        }
        format!("git {action} failed with status {:?}", self.status_code)
    }
}

const MAX_BOUNDED_STDERR_BYTES: usize = 256 * 1024;
const PIPE_READ_CHUNK_BYTES: usize = 8 * 1024;

fn spawn_bounded_reader<R: std::io::Read + Send + 'static>(
    mut reader: R,
    max_bytes: usize,
    name: &'static str,
) -> Result<std::sync::mpsc::Receiver<(Vec<u8>, bool)>, std::io::Error> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new().name(name.into()).spawn(move || {
        let (mut collected, mut truncated) = (Vec::new(), false);
        let mut chunk = [0u8; PIPE_READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if collected.len() < max_bytes {
                        let keep = (max_bytes - collected.len()).min(n);
                        collected.extend_from_slice(&chunk[..keep]);
                        if keep < n {
                            truncated = true;
                        }
                    } else {
                        truncated = true;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = tx.send((collected, truncated));
    })?;
    Ok(rx)
}

fn kill_and_wait(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Run `git -c core.quotepath=false <args...>` in `cwd` with bounded stdout/stderr
/// draining and a hard wall-clock timeout.
pub fn run_git_bounded(
    cwd: &Path,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Result<GitCommandOutput, String> {
    let mut command = Command::new(git_bin());
    command
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(cwd);
    run_command_bounded(command, args.first().copied().unwrap_or("command"), timeout, max_bytes)
}

fn run_command_bounded(
    mut command: Command,
    action: &str,
    timeout: Duration,
    max_bytes: usize,
) -> Result<GitCommandOutput, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command.spawn().map_err(|err| format!("failed to run git {action}: {err}"))?;
    let Some(stdout) = child.stdout.take() else {
        kill_and_wait(&mut child);
        return Err(format!("failed to capture stdout for git {action}"));
    };
    let Some(stderr) = child.stderr.take() else {
        kill_and_wait(&mut child);
        return Err(format!("failed to capture stderr for git {action}"));
    };

    let stderr_limit = max_bytes.clamp(64 * 1024, MAX_BOUNDED_STDERR_BYTES);
    let stdout_rx = spawn_bounded_reader(stdout, max_bytes, "git-bounded-out").map_err(|err| {
        kill_and_wait(&mut child);
        format!("failed to spawn stdout reader for git {action}: {err}")
    })?;
    let stderr_rx = spawn_bounded_reader(stderr, stderr_limit, "git-bounded-err").map_err(|err| {
        kill_and_wait(&mut child);
        format!("failed to spawn stderr reader for git {action}: {err}")
    })?;

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_and_wait(&mut child);
                return Err(format!("git {action} timed out after {}ms", timeout.as_millis()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(err) => {
                kill_and_wait(&mut child);
                return Err(format!("failed waiting for git {action}: {err}"));
            }
        }
    };

    let grace = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(500));
    let (stdout, stdout_truncated) = stdout_rx
        .recv_timeout(grace)
        .map_err(|_| format!("git {action} stdout drain timed out"))?;
    let (stderr, stderr_truncated) = stderr_rx
        .recv_timeout(Duration::from_millis(500))
        .unwrap_or_else(|_| (Vec::new(), false));

    Ok(GitCommandOutput {
        status_code: status.code(),
        success: status.success(),
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    })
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

    #[test]
    fn bounded_command_drains_large_output_and_enforces_byte_cap() {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Write(('z' * 262144))",
        ]);
        let out = super::run_command_bounded(
            command,
            "large-output",
            std::time::Duration::from_secs(10),
            1024,
        )
        .expect("bounded drain should succeed without pipe deadlock");
        assert!(out.success);
        assert!(out.stdout_truncated);
        assert_eq!(out.stdout.len(), 1024);
    }

    #[test]
    fn bounded_command_kills_process_on_timeout() {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        let err = super::run_command_bounded(
            command,
            "hang",
            std::time::Duration::from_millis(120),
            4096,
        )
        .expect_err("hung command must time out");
        assert!(err.contains("timed out"), "unexpected error: {err}");
    }
}
