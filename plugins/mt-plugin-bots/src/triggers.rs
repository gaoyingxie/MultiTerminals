//! Pure-local event triggers (`UnmergedWorktree`, `CiFailure`, `PrReviewComment`, `FileChange`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

use super::store::file_mtime_ms;
use super::types::{BotRecord, BotTrigger, BotTriggerEvaluateResult, BotTriggerKind};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CMD_TIMEOUT: Duration = Duration::from_millis(3500);
const WAIT_POLL: Duration = Duration::from_millis(25);
const MAX_CMD_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_FILE_WALK_DEPTH: usize = 6;
const MAX_FILE_WALK_COUNT: usize = 5000;

pub const TRIGGER_AUTOMATION_PREFIX: &str = "trigger:";
pub const TRIGGER_SWEEP_INTERVAL_SECS: u64 = 60;

const IGNORED_DIRS: &[&str] = &[
    ".git", ".cache", ".pi", "node_modules", "target", "gen", "dist", "out", "release",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerMatch {
    pub fingerprint: String,
    pub summary: String,
    pub details: String,
    pub project_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalProbeOutcome {
    Matched(TriggerMatch),
    NoMatch { summary: String, baseline_fingerprint: Option<String> },
    Unavailable { summary: String },
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerTransition {
    pub updated_trigger: BotTrigger,
    pub matched: bool,
    pub fired: bool,
    pub deduped: bool,
    pub in_cooldown: bool,
    pub baseline_established: bool,
    pub summary: String,
    pub fingerprint: Option<String>,
    pub error: Option<String>,
    pub fire_match: Option<TriggerMatch>,
}

impl TriggerTransition {
    fn base(updated_trigger: BotTrigger, summary: String) -> Self {
        Self {
            updated_trigger, matched: false, fired: false, deduped: false, in_cooldown: false,
            baseline_established: false, summary, fingerprint: None, error: None, fire_match: None,
        }
    }
}

pub fn trigger_automation_id(trigger_id: &str) -> String { format!("{TRIGGER_AUTOMATION_PREFIX}{trigger_id}") }

pub fn resolve_target_paths(trigger: &BotTrigger, bot: &BotRecord) -> Vec<PathBuf> {
    if let Some(p) = trigger.project_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return vec![PathBuf::from(p)];
    }
    let (mut seen, mut out) = (BTreeSet::new(), Vec::new());
    for lp in &bot.linked_projects {
        let trimmed = lp.path.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(PathBuf::from(trimmed));
        }
    }
    out
}

pub fn decide_trigger_transition(trigger: &BotTrigger, outcome: EvalProbeOutcome, now_ms: u64) -> TriggerTransition {
    let mut next = trigger.clone();
    next.last_checked_at = Some(now_ms);
    match outcome {
        EvalProbeOutcome::Error(err) => {
            next.last_error = Some(err.clone());
            next.updated_at = now_ms;
            let mut t = TriggerTransition::base(next, err.clone());
            t.error = Some(err);
            t
        }
        EvalProbeOutcome::Unavailable { summary } => {
            next.last_error = None;
            TriggerTransition::base(next, summary)
        }
        EvalProbeOutcome::NoMatch { summary, baseline_fingerprint } => {
            next.last_error = None;
            let mut baseline_established = false;
            if let Some(ref fp) = baseline_fingerprint {
                if next.last_fingerprint.is_none() {
                    next.last_fingerprint = Some(fp.clone());
                    next.updated_at = now_ms;
                    baseline_established = true;
                }
            }
            let mut t = TriggerTransition::base(next, summary);
            t.baseline_established = baseline_established;
            t.fingerprint = baseline_fingerprint;
            t
        }
        EvalProbeOutcome::Matched(m) => {
            next.last_error = None;
            if next.last_fingerprint.as_deref() == Some(m.fingerprint.as_str()) {
                let mut t = if trigger.kind == BotTriggerKind::FileChange {
                    TriggerTransition::base(next, "No file changes since last snapshot".into())
                } else {
                    let mut tr = TriggerTransition::base(next, format!("Already seen (deduped): {}", m.summary));
                    tr.matched = true;
                    tr.deduped = true;
                    tr
                };
                t.fingerprint = Some(m.fingerprint);
                return t;
            }
            if let Some(last_fired) = next.last_fired_at {
                let cooldown_ms = next.cooldown_secs.saturating_mul(1000);
                let elapsed = now_ms.saturating_sub(last_fired);
                if cooldown_ms > 0 && elapsed < cooldown_ms {
                    let rem = (cooldown_ms - elapsed).div_ceil(1000);
                    let mut t = TriggerTransition::base(next, format!("Matched ({}), in cooldown ({rem}s remaining)", m.summary));
                    t.matched = true;
                    t.in_cooldown = true;
                    t.fingerprint = Some(m.fingerprint);
                    return t;
                }
            }
            next.last_fired_at = Some(now_ms);
            next.last_fingerprint = Some(m.fingerprint.clone());
            next.updated_at = now_ms;
            let mut t = TriggerTransition::base(next, m.summary.clone());
            t.matched = true;
            t.fired = true;
            t.fingerprint = Some(m.fingerprint.clone());
            t.fire_match = Some(m);
            t
        }
    }
}

pub fn build_trigger_prompt(trigger: &BotTrigger, m: &TriggerMatch) -> String {
    let base = trigger.prompt_template.trim();
    let project_line = m.project_path.as_deref().filter(|s| !s.trim().is_empty())
        .map(|s| format!("- Project: {s}\n")).unwrap_or_default();
    let header = format!(
        "## Local Event Trigger: {}\n- Kind: {}\n- Summary: {}\n{project_line}- Fingerprint: {}\n\n### Event Context\n{}",
        trigger.title, trigger.kind.label(), m.summary, m.fingerprint, m.details.trim()
    );
    if base.is_empty() { format!("{header}\n\nInspect the event above and take appropriate action.") }
    else { format!("{header}\n\n### Instructions\n{base}") }
}

pub fn build_evaluate_result(t: TriggerTransition, run_id: Option<String>, suggestion_id: Option<String>) -> BotTriggerEvaluateResult {
    BotTriggerEvaluateResult {
        trigger: t.updated_trigger, matched: t.matched, fired: t.fired, deduped: t.deduped,
        in_cooldown: t.in_cooldown, baseline_established: t.baseline_established,
        summary: t.summary, fingerprint: t.fingerprint, error: t.error, run_id, suggestion_id,
    }
}

pub fn evaluate_trigger_probe(trigger: &BotTrigger, bot: &BotRecord) -> EvalProbeOutcome {
    let paths = resolve_target_paths(trigger, bot);
    if paths.is_empty() {
        return EvalProbeOutcome::Unavailable { summary: "No project path or linked project configured".into() };
    }
    if let Some(explicit) = trigger.project_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !Path::new(explicit).exists() {
            return EvalProbeOutcome::Error(format!("Configured project path does not exist: {explicit}"));
        }
    }
    let existing: Vec<PathBuf> = paths.into_iter().filter(|p| p.is_dir()).collect();
    if existing.is_empty() {
        return EvalProbeOutcome::Error("Target project directories do not exist".into());
    }
    let pattern = trigger.glob_or_pattern.as_deref().map(str::trim).filter(|s| !s.is_empty());
    match trigger.kind {
        BotTriggerKind::UnmergedWorktree => evaluate_unmerged_worktrees(&existing, pattern),
        BotTriggerKind::CiFailure => evaluate_ci_failures(&existing, pattern),
        BotTriggerKind::PrReviewComment => evaluate_pr_reviews(&existing, pattern),
        BotTriggerKind::FileChange => evaluate_file_changes(&existing, pattern, trigger.last_fingerprint.is_some()),
    }
}

pub(crate) fn run_command_bounded(exe: &str, args: &[&str], cwd: &Path) -> Result<String, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args).current_dir(cwd)
        .env("GH_PROMPT_DISABLED", "1").env("NO_COLOR", "1").env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| format!("failed to spawn {exe}: {e}"))?;
    let stdout_h = child.stdout.take().map(spawn_bounded_reader);
    let stderr_h = child.stderr.take().map(spawn_bounded_reader);
    let deadline = Instant::now() + CMD_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) if Instant::now() >= deadline => { let _ = child.kill(); let _ = child.wait(); break None; }
            Ok(None) => thread::sleep(WAIT_POLL),
            Err(e) => { let _ = child.kill(); let _ = child.wait(); return Err(format!("{exe} wait failed: {e}")); }
        }
    };
    let Some(status) = status else { return Err(format!("{exe} timed out after {}ms", CMD_TIMEOUT.as_millis())); };
    let read_out = |h: Option<thread::JoinHandle<Vec<u8>>>| {
        h.and_then(|j| j.join().ok()).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
    };
    let (stdout, stderr) = (read_out(stdout_h), read_out(stderr_h));
    if !status.success() {
        let msg = stderr.trim();
        return Err(if msg.is_empty() { format!("{exe} exited with status {status}") } else { msg.to_string() });
    }
    Ok(stdout)
}

fn spawn_bounded_reader<R: Read + Send + 'static>(reader: R) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.take(MAX_CMD_OUTPUT_BYTES as u64).read_to_end(&mut buf);
        buf
    })
}

pub(crate) fn find_git_exe() -> Option<String> {
    mt_host::which::which("git.exe").or_else(|| mt_host::which::which("git"))
}

pub(crate) fn find_gh_exe() -> Option<String> {
    mt_host::which::which("gh.exe").or_else(|| mt_host::which::which("gh"))
}

fn has_github_remote(git_exe: &str, repo: &Path) -> bool {
    run_command_bounded(git_exe, &["remote", "-v"], repo)
        .is_ok_and(|out| out.lines().any(|l| l.to_ascii_lowercase().contains("github.com")))
}

pub fn matches_glob_or_pattern(candidate: &str, pattern_list: Option<&str>) -> bool {
    let Some(raw) = pattern_list else { return true };
    let patterns: Vec<&str> = raw.split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim).filter(|s| !s.is_empty()).collect();
    if patterns.is_empty() { return true; }
    let norm_cand = candidate.replace('\\', "/");
    let cand_lc = norm_cand.to_ascii_lowercase();
    let file_lc = cand_lc.rsplit('/').next().unwrap_or(&cand_lc);
    patterns.iter().any(|pat| {
        let pat_lc = pat.replace('\\', "/").to_ascii_lowercase();
        if pat_lc.starts_with('.') && !pat_lc.contains(['/', '*']) {
            return cand_lc.ends_with(&pat_lc);
        }
        if !pat_lc.contains(['*', '?']) {
            return cand_lc.contains(&pat_lc);
        }
        if !pat_lc.contains('/') { glob_match(&pat_lc, file_lc) || glob_match(&pat_lc, &cand_lc) }
        else { glob_match(&pat_lc, &cand_lc) }
    })
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    glob_match_chars(&p, &t)
}

fn glob_match_chars(p: &[char], t: &[char]) -> bool {
    if p.is_empty() { return t.is_empty(); }
    if p.len() >= 2 && p[0] == '*' && p[1] == '*' {
        let idx = if p.get(2) == Some(&'/') { 3 } else { 2 };
        return (0..=t.len()).any(|i| glob_match_chars(&p[idx..], &t[i..]));
    }
    if p[0] == '*' {
        for i in 0..=t.len() {
            if i > 0 && t[i - 1] == '/' { break; }
            if glob_match_chars(&p[1..], &t[i..]) { return true; }
        }
        return false;
    }
    !t.is_empty() && (p[0] == '?' || p[0] == t[0]) && glob_match_chars(&p[1..], &t[1..])
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorktreeEntry { path: String, head_sha: String, branch: Option<String> }

fn parse_worktree_porcelain(raw: &str) -> Vec<WorktreeEntry> {
    let (mut entries, mut cur_path, mut cur_sha, mut cur_branch) = (Vec::new(), None, String::new(), None);
    for line in raw.lines().chain(std::iter::once("")) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let Some(path) = cur_path.take() {
                entries.push(WorktreeEntry { path, head_sha: std::mem::take(&mut cur_sha), branch: cur_branch.take() });
            }
            cur_sha.clear();
            cur_branch = None;
        } else if let Some(rest) = trimmed.strip_prefix("worktree ") {
            cur_path = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("HEAD ") {
            cur_sha = rest.trim().to_string();
        } else if let Some(rest) = trimmed.strip_prefix("branch ") {
            let b = rest.trim();
            cur_branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
        }
    }
    entries
}

fn evaluate_unmerged_worktrees(paths: &[PathBuf], pattern: Option<&str>) -> EvalProbeOutcome {
    let Some(git_exe) = find_git_exe() else {
        return EvalProbeOutcome::Unavailable { summary: "git CLI not found; skipped unmerged worktree check".into() };
    };
    let (mut any_git, mut fp_tokens, mut details, mut matched_repo) = (false, BTreeSet::new(), Vec::new(), None);
    for repo in paths {
        if run_command_bounded(&git_exe, &["rev-parse", "--is-inside-work-tree"], repo).map(|s| s.trim() == "true") != Ok(true) {
            continue;
        }
        any_git = true;
        let repo_label = repo.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
        let worktrees = parse_worktree_porcelain(&run_command_bounded(&git_exe, &["worktree", "list", "--porcelain"], repo).unwrap_or_default());
        let branch_to_wt: BTreeMap<String, String> = worktrees.iter()
            .filter_map(|wt| wt.branch.as_ref().map(|b| (b.clone(), wt.path.clone()))).collect();

        let mut seen = BTreeSet::new();
        let unmerged = run_command_bounded(&git_exe, &["for-each-ref", "--no-merged=HEAD", "--format=%(refname:short)|%(objectname)", "refs/heads"], repo).unwrap_or_default();
        for line in unmerged.lines() {
            let Some((branch, sha)) = line.trim().split_once('|') else { continue };
            let branch = branch.trim();
            if !matches_glob_or_pattern(branch, pattern) { continue; }
            let sha_short: String = sha.trim().chars().take(12).collect();
            seen.insert(branch.to_string());
            fp_tokens.insert(format!("{repo_label}:{branch}@{sha_short}"));
            matched_repo.get_or_insert_with(|| repo.display().to_string());
            details.push(match branch_to_wt.get(branch) {
                Some(wt_path) => format!("- Branch `{branch}` ({sha_short}) in worktree {wt_path}"),
                None => format!("- Unmerged branch `{branch}` ({sha_short}) in {}", repo.display()),
            });
        }
        for wt in worktrees.iter().skip(1) {
            if let Some(ref br) = wt.branch {
                if seen.contains(br) || (!br.starts_with("mt-worker/") && pattern.is_none()) || !matches_glob_or_pattern(br, pattern) {
                    continue;
                }
            } else if wt.head_sha.is_empty() { continue; }
            if run_command_bounded(&git_exe, &["merge-base", "--is-ancestor", &wt.head_sha, "HEAD"], repo).is_err() {
                let label = wt.branch.as_deref().unwrap_or("detached");
                let sha_short: String = wt.head_sha.chars().take(12).collect();
                fp_tokens.insert(format!("{repo_label}:wt:{label}@{sha_short}"));
                matched_repo.get_or_insert_with(|| repo.display().to_string());
                details.push(format!("- Unmerged worktree `{label}` ({sha_short}) at {}", wt.path));
            }
        }
    }
    if !any_git { return EvalProbeOutcome::Unavailable { summary: "No git repository found at target path".into() }; }
    if fp_tokens.is_empty() { return EvalProbeOutcome::NoMatch { summary: "No unmerged branches or worktrees found".into(), baseline_fingerprint: None }; }
    let count = details.len();
    EvalProbeOutcome::Matched(TriggerMatch {
        fingerprint: format!("unmerged:{}", fp_tokens.into_iter().collect::<Vec<_>>().join(",")),
        summary: format!("{count} unmerged {}", if count == 1 { "branch/worktree" } else { "branches/worktrees" }),
        details: details.join("\n"),
        project_path: matched_repo,
    })
}

fn evaluate_gh_repos(
    paths: &[PathBuf],
    check_label: &str,
    gh_args: &[&str],
    no_match_msg: &str,
    parse: impl Fn(&str, Option<String>) -> Result<Option<TriggerMatch>, String>,
) -> EvalProbeOutcome {
    let Some(gh_exe) = find_gh_exe() else {
        return EvalProbeOutcome::Unavailable { summary: format!("gh CLI not found; skipped {check_label}") };
    };
    let Some(git_exe) = find_git_exe() else {
        return EvalProbeOutcome::Unavailable { summary: format!("git CLI not found; skipped {check_label}") };
    };
    let mut checked_any = false;
    for repo in paths {
        if !has_github_remote(&git_exe, repo) { continue; }
        checked_any = true;
        let stdout = match run_command_bounded(&gh_exe, gh_args, repo) {
            Ok(out) => out,
            Err(err) => return EvalProbeOutcome::Error(err),
        };
        match parse(&stdout, Some(repo.display().to_string())) {
            Ok(Some(m)) => return EvalProbeOutcome::Matched(m),
            Ok(None) => continue,
            Err(err) => return EvalProbeOutcome::Error(err),
        }
    }
    if !checked_any {
        return EvalProbeOutcome::Unavailable { summary: "No GitHub remote found for target project".into() };
    }
    EvalProbeOutcome::NoMatch { summary: no_match_msg.into(), baseline_fingerprint: None }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhRunEntry {
    database_id: u64,
    #[serde(default)] conclusion: Option<String>,
    #[serde(default)] status: String,
    #[serde(default)] head_branch: String,
    #[serde(default)] name: String,
    #[serde(default)] url: String,
}

pub fn parse_and_evaluate_ci_runs(json_raw: &str, pattern: Option<&str>, project_path: Option<String>) -> Result<Option<TriggerMatch>, String> {
    let mut runs: Vec<GhRunEntry> = serde_json::from_str(json_raw)
        .map_err(|e| format!("failed to parse gh run list JSON: {e}"))?;
    runs.sort_by_key(|r| std::cmp::Reverse(r.database_id));
    let Some(run) = runs.into_iter().find(|r| {
        r.status.eq_ignore_ascii_case("completed")
            && pattern.is_none_or(|p| matches_glob_or_pattern(&r.head_branch, Some(p)) || matches_glob_or_pattern(&r.name, Some(p)))
    }) else { return Ok(None) };
    let conclusion = run.conclusion.as_deref().unwrap_or("");
    if !conclusion.eq_ignore_ascii_case("failure") { return Ok(None); }
    Ok(Some(TriggerMatch {
        fingerprint: format!("ci_failure:{}", run.database_id),
        summary: format!("CI failed: {} on {} (#{})", run.name, run.head_branch, run.database_id),
        details: format!("- Workflow: {}\n- Branch: `{}`\n- Run ID: {}\n- Conclusion: {}\n- URL: {}",
            run.name, run.head_branch, run.database_id, conclusion, run.url),
        project_path,
    }))
}

fn evaluate_ci_failures(paths: &[PathBuf], pattern: Option<&str>) -> EvalProbeOutcome {
    evaluate_gh_repos(
        paths, "CI failure check",
        &["run", "list", "--limit", "10", "--json", "databaseId,conclusion,status,headBranch,name,url"],
        "Latest CI runs did not transition to failure",
        |stdout, repo| parse_and_evaluate_ci_runs(stdout, pattern, repo),
    )
}

fn deserialize_count_or_array<'de, D: Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum CountOrArray { Count(usize), Array(Vec<serde_json::Value>), Null }
    Ok(match Option::<CountOrArray>::deserialize(deserializer)? {
        Some(CountOrArray::Count(n)) => n,
        Some(CountOrArray::Array(arr)) => arr.len(),
        _ => 0,
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPrEntry {
    number: u64,
    #[serde(default)] title: String,
    #[serde(default)] url: String,
    #[serde(default)] updated_at: String,
    #[serde(default)] head_ref_name: String,
    #[serde(default, deserialize_with = "deserialize_count_or_array")] comments: usize,
    #[serde(default, deserialize_with = "deserialize_count_or_array")] reviews: usize,
}

pub fn parse_and_evaluate_pr_reviews(json_raw: &str, pattern: Option<&str>, project_path: Option<String>) -> Result<Option<TriggerMatch>, String> {
    let mut prs: Vec<GhPrEntry> = serde_json::from_str(json_raw)
        .map_err(|e| format!("failed to parse gh pr list JSON: {e}"))?;
    prs.retain(|pr| {
        pr.comments + pr.reviews > 0 && pattern.is_none_or(|pat| {
            matches_glob_or_pattern(&pr.head_ref_name, Some(pat))
                || matches_glob_or_pattern(&pr.title, Some(pat))
                || matches_glob_or_pattern(&format!("#{}", pr.number), Some(pat))
        })
    });
    if prs.is_empty() { return Ok(None); }
    prs.sort_by_key(|p| p.number);
    let fp_tokens: Vec<String> = prs.iter().map(|p| format!("#{}@{}:c{}:r{}", p.number, p.updated_at, p.comments, p.reviews)).collect();
    let details: Vec<String> = prs.iter().map(|p| format!("- PR #{} ({}) [`{}`]: {} comment(s), {} review(s) — {}",
        p.number, p.title, p.head_ref_name, p.comments, p.reviews, p.url)).collect();
    let count = prs.len();
    Ok(Some(TriggerMatch {
        fingerprint: format!("pr_review:{}", fp_tokens.join(",")),
        summary: format!("{count} open {} with review/comment activity", if count == 1 { "PR" } else { "PRs" }),
        details: details.join("\n"),
        project_path,
    }))
}

fn evaluate_pr_reviews(paths: &[PathBuf], pattern: Option<&str>) -> EvalProbeOutcome {
    evaluate_gh_repos(
        paths, "PR review check",
        &["pr", "list", "--state", "open", "--limit", "15", "--json", "number,title,url,updatedAt,headRefName,comments,reviews"],
        "No open PRs with review comments found",
        |stdout, repo| parse_and_evaluate_pr_reviews(stdout, pattern, repo),
    )
}

fn walk_files_bounded(root: &Path, rel_prefix: &str, depth: usize, pattern: Option<&str>, out: &mut Vec<(String, u64, u128)>) {
    if depth > MAX_FILE_WALK_DEPTH || out.len() >= MAX_FILE_WALK_COUNT { return; }
    let Ok(entries) = fs::read_dir(root) else { return };
    let mut dir_entries: Vec<fs::DirEntry> = entries.flatten().collect();
    dir_entries.sort_by_key(|e| e.file_name());
    for entry in dir_entries {
        if out.len() >= MAX_FILE_WALK_COUNT { break; }
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() { continue; }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let rel = if rel_prefix.is_empty() { name_str.to_string() } else { format!("{rel_prefix}/{name_str}") };
        if ft.is_dir() {
            if !IGNORED_DIRS.iter().any(|ig| name_str.eq_ignore_ascii_case(ig)) {
                walk_files_bounded(&entry.path(), &rel, depth + 1, pattern, out);
            }
        } else if ft.is_file() && matches_glob_or_pattern(&rel, pattern) {
            if let Ok(meta) = entry.metadata() {
                out.push((rel, meta.len(), file_mtime_ms(&meta) as u128));
            }
        }
    }
}

pub fn evaluate_file_changes(paths: &[PathBuf], pattern: Option<&str>, had_baseline: bool) -> EvalProbeOutcome {
    let (mut entries, multi) = (Vec::new(), paths.len() > 1);
    for root in paths {
        let prefix = if multi { root.file_name().and_then(|n| n.to_str()).unwrap_or("root") } else { "" };
        walk_files_bounded(root, prefix, 0, pattern, &mut entries);
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (rel, len, mtime) in &entries {
        hasher.update(rel.as_bytes());
        hasher.update(b"|");
        hasher.update(len.to_le_bytes());
        hasher.update(mtime.to_le_bytes());
        hasher.update(b"\n");
    }
    let hex: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    let count = entries.len();
    let fingerprint = format!("files:{count}:{hex}");
    if !had_baseline {
        return EvalProbeOutcome::NoMatch {
            summary: format!("Baseline snapshot recorded ({count} matched files)"),
            baseline_fingerprint: Some(fingerprint),
        };
    }
    let sample: Vec<String> = entries.iter().take(8).map(|(r, l, _)| format!("- {r} ({l} bytes)")).collect();
    let details = if sample.is_empty() {
        format!("Matched files count: {count} (all watched files removed or unmatched)")
    } else {
        format!("Matched files ({count} total, sample):\n{}", sample.join("\n"))
    };
    EvalProbeOutcome::Matched(TriggerMatch {
        fingerprint,
        summary: format!("File snapshot changed ({count} matched files)"),
        details,
        project_path: paths.first().map(|p| p.display().to_string()),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::BotStore;
    use crate::types::{BotTriggerAction, BotTriggersFile, BOTS_STORE_VERSION};


    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "mt_triggers_{label}_{}_{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create tempdir");
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn make_trigger(kind: BotTriggerKind) -> BotTrigger {
        BotTrigger {
            id: "trig_1".to_string(),
            bot_id: "bot_1".to_string(),
            title: "Test trigger".to_string(),
            kind,
            enabled: true,
            project_path: None,
            glob_or_pattern: None,
            prompt_template: "Handle event".to_string(),
            action: BotTriggerAction::RunAutomation,
            cooldown_secs: 900,
            last_checked_at: None,
            last_fired_at: None,
            last_fingerprint: None,
            last_error: None,
            created_at: 1_000,
            updated_at: 1_000,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn tolerant_json_roundtrip_preserves_extra_and_future_records() {
        let dir = TempDir::new("json");
        let store = BotStore::new(dir.path());
        fs::create_dir_all(store.bots_dir()).expect("mkdir bots");

        let raw_json = serde_json::json!({
            "version": 99,
            "futureRootFlag": "keep-me",
            "triggers": [
                {
                    "id": "trig_ok",
                    "botId": "bot_1",
                    "title": "Watch worktrees",
                    "kind": "unmerged_worktree",
                    "enabled": true,
                    "promptTemplate": "Check branch",
                    "action": "create_suggestion",
                    "cooldownSecs": 600,
                    "futureField": { "nested": 42 }
                },
                {
                    "id": "trig_future_kind",
                    "botId": "bot_1",
                    "title": "Future trigger",
                    "kind": "some_future_event_v9",
                    "promptTemplate": "noop"
                }
            ]
        });
        fs::write(
            store.triggers_path(),
            serde_json::to_string_pretty(&raw_json).unwrap(),
        )
        .unwrap();

        let loaded = store.load_triggers();
        assert_eq!(loaded.version, 99);
        assert_eq!(loaded.triggers.len(), 1);
        assert_eq!(loaded.triggers[0].id, "trig_ok");
        assert_eq!(loaded.triggers[0].action, BotTriggerAction::CreateSuggestion);
        assert_eq!(loaded.triggers[0].cooldown_secs, 600);
        assert!(loaded.triggers[0].extra.contains_key("futureField"));
        assert_eq!(loaded.preserved_triggers.len(), 1);
        assert!(loaded.extra.contains_key("futureRootFlag"));

        store.save_triggers(&loaded).expect("save_triggers");
        let saved_text = fs::read_to_string(store.triggers_path()).unwrap();
        let reparsed: serde_json::Value = serde_json::from_str(&saved_text).unwrap();
        assert_eq!(reparsed["version"], 99);
        assert_eq!(reparsed["futureRootFlag"], "keep-me");
        assert_eq!(reparsed["triggers"].as_array().unwrap().len(), 2);
        assert_eq!(reparsed["triggers"][0]["futureField"]["nested"], 42);
        assert_eq!(reparsed["triggers"][1]["kind"], "some_future_event_v9");
        let _ = BOTS_STORE_VERSION;
        let _ = BotTriggersFile::default();
    }

    #[test]
    fn cooldown_and_fingerprint_dedupe_behave_deterministically() {
        let mut trigger = make_trigger(BotTriggerKind::CiFailure);
        trigger.cooldown_secs = 60;

        let match_1 = TriggerMatch {
            fingerprint: "ci_failure:101".to_string(),
            summary: "CI failed #101".to_string(),
            details: "details".to_string(),
            project_path: None,
        };

        // 1. First match fires.
        let t1 = decide_trigger_transition(&trigger, EvalProbeOutcome::Matched(match_1.clone()), 10_000);
        assert!(t1.matched && t1.fired && !t1.deduped && !t1.in_cooldown);
        assert_eq!(t1.updated_trigger.last_fired_at, Some(10_000));
        assert_eq!(
            t1.updated_trigger.last_fingerprint.as_deref(),
            Some("ci_failure:101")
        );

        // 2. Same fingerprint is deduped even after cooldown.
        let t2 = decide_trigger_transition(
            &t1.updated_trigger,
            EvalProbeOutcome::Matched(match_1),
            100_000,
        );
        assert!(t2.matched && !t2.fired && t2.deduped && !t2.in_cooldown);

        // 3. New fingerprint within cooldown (10_000 + 30_000 < 10_000 + 60_000) is blocked by cooldown.
        let match_2 = TriggerMatch {
            fingerprint: "ci_failure:102".to_string(),
            summary: "CI failed #102".to_string(),
            details: "details 2".to_string(),
            project_path: None,
        };
        let t3 = decide_trigger_transition(
            &t2.updated_trigger,
            EvalProbeOutcome::Matched(match_2.clone()),
            40_000,
        );
        assert!(t3.matched && !t3.fired && !t3.deduped && t3.in_cooldown);
        assert_eq!(
            t3.updated_trigger.last_fingerprint.as_deref(),
            Some("ci_failure:101")
        );

        // 4. Same new fingerprint once cooldown expires fires!
        let t4 = decide_trigger_transition(
            &t3.updated_trigger,
            EvalProbeOutcome::Matched(match_2),
            71_000,
        );
        assert!(t4.matched && t4.fired && !t4.deduped && !t4.in_cooldown);
        assert_eq!(
            t4.updated_trigger.last_fingerprint.as_deref(),
            Some("ci_failure:102")
        );
    }

    #[test]
    fn file_change_establishes_baseline_then_detects_changes_ignoring_excluded_dirs() {
        let dir = TempDir::new("files");
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        // Build artifacts and agent logs: a rebuild must not look like a code change.
        for ignored in [".cache/renderer", ".pi/sessions", "release", "dist", "out", "gen"] {
            fs::create_dir_all(root.join(ignored)).unwrap();
            fs::write(root.join(ignored).join("build.rs"), "// artifact\n").unwrap();
        }
        fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "ignored\n").unwrap();
        fs::write(root.join("target/debug/out.txt"), "ignored\n").unwrap();

        let mut trigger = make_trigger(BotTriggerKind::FileChange);
        trigger.glob_or_pattern = Some("*.rs".to_string());
        trigger.cooldown_secs = 0;

        // First probe establishes baseline without firing.
        let probe1 = evaluate_file_changes(&[root.to_path_buf()], Some("*.rs"), false);
        let t1 = decide_trigger_transition(&trigger, probe1, 1_000);
        assert!(!t1.fired);
        assert!(t1.baseline_established);
        assert!(t1.updated_trigger.last_fingerprint.is_some());

        // Writing inside node_modules/target or touching unrelated .txt does not trigger change.
        fs::write(root.join("node_modules/pkg/extra.rs"), "// ignored\n").unwrap();
        // A rebuild rewrites these matching files; still not a project change.
        for ignored in [".cache/renderer", ".pi/sessions", "release", "dist", "out", "gen"] {
            fs::write(root.join(ignored).join("artifact.rs"), "// rebuilt\n").unwrap();
        }
        fs::write(root.join("src/notes.txt"), "not rust\n").unwrap();
        let probe2 = evaluate_file_changes(&[root.to_path_buf()], Some("*.rs"), true);
        let t2 = decide_trigger_transition(&t1.updated_trigger, probe2, 2_000);
        assert!(!t2.matched && !t2.fired);

        // Adding a matching .rs file triggers change.
        fs::write(root.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
        let probe3 = evaluate_file_changes(&[root.to_path_buf()], Some("*.rs"), true);
        let t3 = decide_trigger_transition(&t2.updated_trigger, probe3, 3_000);
        assert!(t3.matched && t3.fired);

        // Re-checking with no further edits is quiet.
        let probe4 = evaluate_file_changes(&[root.to_path_buf()], Some("*.rs"), true);
        let t4 = decide_trigger_transition(&t3.updated_trigger, probe4, 4_000);
        assert!(!t4.matched && !t4.fired);
    }

    #[test]
    fn unmerged_worktree_detects_unmerged_branch_in_temp_git_repo() {
        let Some(git_exe) = find_git_exe() else {
            return;
        };
        let dir = TempDir::new("git");
        let repo = dir.path();

        let run_git = |args: &[&str]| {
            let out = Command::new(&git_exe)
                .args(args)
                .current_dir(repo)
                .output()
                .expect("git cmd");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@example.com"]);
        run_git(&["config", "user.name", "Test"]);
        fs::write(repo.join("README.md"), "init\n").unwrap();
        run_git(&["add", "README.md"]);
        run_git(&["commit", "-m", "init"]);

        // Clean repo: no unmerged branches.
        let res_clean = evaluate_unmerged_worktrees(&[repo.to_path_buf()], None);
        assert!(matches!(res_clean, EvalProbeOutcome::NoMatch { .. }));

        // Create unmerged worker branch with a commit, then switch back to main.
        run_git(&["checkout", "-b", "mt-worker/job-1"]);
        fs::write(repo.join("worker.txt"), "work\n").unwrap();
        run_git(&["add", "worker.txt"]);
        run_git(&["commit", "-m", "worker commit"]);
        run_git(&["checkout", "main"]);

        let res_unmerged = evaluate_unmerged_worktrees(&[repo.to_path_buf()], Some("mt-worker/*"));
        match res_unmerged {
            EvalProbeOutcome::Matched(m) => {
                assert!(m.fingerprint.contains("mt-worker/job-1@"));
                assert!(m.details.contains("mt-worker/job-1"));
            }
            other => panic!("expected Matched, got {other:?}"),
        }

        // Merge it -> back to NoMatch.
        run_git(&["merge", "--no-ff", "mt-worker/job-1", "-m", "merge worker"]);
        let res_merged = evaluate_unmerged_worktrees(&[repo.to_path_buf()], Some("mt-worker/*"));
        assert!(matches!(res_merged, EvalProbeOutcome::NoMatch { .. }));
    }

    #[test]
    fn ci_failure_and_pr_review_json_payload_parsing() {
        let ci_json = r#"[
            {"databaseId": 100, "conclusion": "success", "status": "completed", "headBranch": "main", "name": "CI", "url": "https://github.com/o/r/actions/runs/100"},
            {"databaseId": 105, "conclusion": "failure", "status": "completed", "headBranch": "feat/triggers", "name": "Build & Test", "url": "https://github.com/o/r/actions/runs/105"},
            {"databaseId": 106, "conclusion": null, "status": "in_progress", "headBranch": "feat/triggers", "name": "Build & Test", "url": "https://github.com/o/r/actions/runs/106"}
        ]"#;
        let ci_match = parse_and_evaluate_ci_runs(ci_json, None, Some("C:/repo".into()))
            .expect("valid ci json")
            .expect("should match latest completed failure");
        assert_eq!(ci_match.fingerprint, "ci_failure:105");
        assert!(ci_match.summary.contains("Build & Test"));

        // If latest completed is success, should not fire.
        let ci_ok_json = r#"[
            {"databaseId": 108, "conclusion": "success", "status": "completed", "headBranch": "main", "name": "Build & Test", "url": "https://github.com/o/r/actions/runs/108"},
            {"databaseId": 105, "conclusion": "failure", "status": "completed", "headBranch": "main", "name": "Build & Test", "url": "https://github.com/o/r/actions/runs/105"}
        ]"#;
        let ci_none = parse_and_evaluate_ci_runs(ci_ok_json, None, None).expect("valid ci ok json");
        assert!(ci_none.is_none());

        let pr_json = r#"[
            {"number": 42, "title": "Add triggers", "url": "https://github.com/o/r/pull/42", "updatedAt": "2026-11-20T12:00:00Z", "headRefName": "feat/triggers", "comments": [{"id": 1}], "reviews": [{"id": 2}, {"id": 3}]},
            {"number": 43, "title": "Empty PR", "url": "https://github.com/o/r/pull/43", "updatedAt": "2026-11-20T12:05:00Z", "headRefName": "chore/empty", "comments": [], "reviews": []}
        ]"#;
        let pr_match = parse_and_evaluate_pr_reviews(pr_json, None, None)
            .expect("valid pr json")
            .expect("should match PR #42");
        assert_eq!(
            pr_match.fingerprint,
            "pr_review:#42@2026-11-20T12:00:00Z:c1:r2"
        );
        assert!(pr_match.details.contains("PR #42"));
        assert!(!pr_match.details.contains("PR #43"));
    }
}
