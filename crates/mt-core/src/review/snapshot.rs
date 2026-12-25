//! Bounded review snapshot and on-demand single-file diff loading.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mt_host::git_worktree::{clean_path_buf, is_path_within, strip_windows_verbatim_prefix};

use crate::git::{run_git_bounded, GitCommandOutput};
use crate::orchestration::{require_global, OrchestrationService, WorkerWorktree};

use super::diff_parse::parse_unified_diff;
use super::{
    ChangeOrigin, DiffLineKind, FileChangeKind, ReviewCommit, ReviewFile, ReviewHunk, ReviewLine,
    ReviewSnapshot, ReviewTarget,
};

const GIT_REVIEW_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FULL_DIFF_BYTES: usize = 2 * 1024 * 1024;
const MAX_META_BYTES: usize = 2 * 1024 * 1024;
const MAX_UNTRACKED_READ_BYTES: usize = 65_537;
const MAX_UNTRACKED_TEXT_BYTES: usize = 65_536;
const BINARY_SNIFF_BYTES: usize = 8 * 1024;
const MAX_UNTRACKED_LINES: usize = 500;
const EMPTY_TREE_SHA: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Bounded preview of an untracked file on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UntrackedPreview {
    pub is_binary: bool,
    pub truncated: bool,
    pub lines: Vec<String>,
}

/// Safely read at most 64 KiB + 1 sentinel byte of an untracked file, sniffing
/// the first 8 KiB for NUL bytes and capping text at 500 lines.
pub(crate) fn read_untracked_bounded(full_path: &Path) -> Result<UntrackedPreview, String> {
    let file = File::open(full_path)
        .map_err(|err| format!("failed to open untracked file {}: {err}", full_path.display()))?;
    let mut buf = Vec::new();
    file.take(MAX_UNTRACKED_READ_BYTES as u64)
        .read_to_end(&mut buf)
        .map_err(|err| format!("failed to read untracked file {}: {err}", full_path.display()))?;

    if buf[..buf.len().min(BINARY_SNIFF_BYTES)].contains(&0u8) {
        return Ok(UntrackedPreview { is_binary: true, truncated: false, lines: Vec::new() });
    }

    let size_truncated = buf.len() > MAX_UNTRACKED_TEXT_BYTES;
    let lossy = String::from_utf8_lossy(&buf[..buf.len().min(MAX_UNTRACKED_TEXT_BYTES)]);
    let body = if size_truncated { lossy.as_ref() } else { lossy.strip_suffix('\n').unwrap_or(&lossy) };
    if body.is_empty() {
        return Ok(UntrackedPreview { is_binary: false, truncated: size_truncated, lines: Vec::new() });
    }

    let mut lines = Vec::new();
    let mut lines_truncated = false;
    for raw_line in body.split('\n') {
        if lines.len() >= MAX_UNTRACKED_LINES {
            lines_truncated = true;
            break;
        }
        lines.push(raw_line.trim_end_matches('\r').to_string());
    }
    Ok(UntrackedPreview { is_binary: false, truncated: size_truncated || lines_truncated, lines })
}

/// Load a bounded [`ReviewSnapshot`] for a Worker worktree or Workspace directory.
pub fn load_review_snapshot(target: &ReviewTarget) -> Result<ReviewSnapshot, String> {
    match target {
        ReviewTarget::Worker { worker_id } => load_worker_review_snapshot(require_global()?.as_ref(), worker_id),
        ReviewTarget::Workspace { cwd, .. } => build_snapshot(target, &resolve_workspace_context(Path::new(cwd))?),
    }
}

/// Load a bounded [`ReviewSnapshot`] for a worker on a specific [`OrchestrationService`].
pub fn load_worker_review_snapshot(
    service: &OrchestrationService,
    worker_id: &str,
) -> Result<ReviewSnapshot, String> {
    let (_, wt) = service.read_worker_worktree(worker_id, None)?;
    if wt.cleaned {
        return Err(format!("worktree for worker {worker_id} has already been cleaned"));
    }
    let target = ReviewTarget::Worker { worker_id: worker_id.to_string() };
    build_snapshot(&target, &resolve_worktree_context(&wt)?)
}

/// Load a single file's diff on demand (used when full snapshot diff was truncated).
pub fn load_single_file_diff(target: &ReviewTarget, path: &str) -> Result<ReviewFile, String> {
    match target {
        ReviewTarget::Worker { worker_id } => load_worker_single_file_diff(require_global()?.as_ref(), worker_id, path),
        ReviewTarget::Workspace { cwd, .. } => load_single_file_from_context(&resolve_workspace_context(Path::new(cwd))?, path),
    }
}

/// Load a single file's diff for a worker on a specific [`OrchestrationService`].
pub fn load_worker_single_file_diff(
    service: &OrchestrationService,
    worker_id: &str,
    path: &str,
) -> Result<ReviewFile, String> {
    let (_, wt) = service.read_worker_worktree(worker_id, None)?;
    if wt.cleaned {
        return Err(format!("worktree for worker {worker_id} has already been cleaned"));
    }
    load_single_file_from_context(&resolve_worktree_context(&wt)?, path)
}

struct ReviewContext {
    repo_root: String,
    work_dir: PathBuf,
    branch: Option<String>,
    base_branch: Option<String>,
    base_ref: String,
    head_commit: Option<String>,
    is_worker: bool,
    merged: bool,
    cleaned: bool,
}

fn resolve_worktree_context(wt: &WorkerWorktree) -> Result<ReviewContext, String> {
    let work_dir = PathBuf::from(&wt.path);
    if !work_dir.exists() {
        return Err(format!("worktree directory no longer exists: {}", wt.path));
    }
    Ok(ReviewContext {
        repo_root: wt.repo_root.clone(),
        head_commit: git_trimmed_opt(&work_dir, &["rev-parse", "HEAD"]),
        work_dir,
        branch: Some(wt.branch.clone()),
        base_branch: wt.base_branch.clone(),
        base_ref: wt.base_commit.clone(),
        is_worker: true,
        merged: wt.merged,
        cleaned: wt.cleaned,
    })
}

fn resolve_workspace_context(cwd: &Path) -> Result<ReviewContext, String> {
    if !cwd.exists() {
        return Err(format!("workspace directory does not exist: {}", cwd.display()));
    }
    let top_out = run_git_bounded(cwd, &["rev-parse", "--show-toplevel"], GIT_REVIEW_TIMEOUT, MAX_META_BYTES)?;
    if !top_out.success {
        return Err(format!("directory is not inside a git repository: {}", cwd.display()));
    }
    let work_dir = clean_path_buf(Path::new(top_out.stdout_lossy().trim()));
    let branch = git_trimmed_opt(&work_dir, &["rev-parse", "--abbrev-ref", "HEAD"]).filter(|b| b != "HEAD");
    let head_commit = git_trimmed_opt(&work_dir, &["rev-parse", "HEAD"]);
    Ok(ReviewContext {
        repo_root: strip_windows_verbatim_prefix(&work_dir),
        work_dir,
        base_branch: branch.clone(),
        branch,
        base_ref: if head_commit.is_some() { "HEAD" } else { EMPTY_TREE_SHA }.to_string(),
        head_commit,
        is_worker: false,
        merged: false,
        cleaned: false,
    })
}

fn build_snapshot(target: &ReviewTarget, ctx: &ReviewContext) -> Result<ReviewSnapshot, String> {
    let status = read_status_porcelain(&ctx.work_dir)?;
    let commits = if ctx.is_worker { read_commits(&ctx.work_dir, &ctx.base_ref)? } else { Vec::new() };
    let committed_paths = if ctx.is_worker && !commits.is_empty() {
        read_committed_paths(&ctx.work_dir, &ctx.base_ref)?
    } else {
        HashSet::new()
    };
    let numstat = read_numstat(&ctx.work_dir, &ctx.base_ref)?;
    let name_status = read_name_status(&ctx.work_dir, &ctx.base_ref)?;

    let diff_out = git_ok(
        &ctx.work_dir,
        &["-c", "diff.mnemonicPrefix=false", "diff", "--no-color", "--unified=3", "--no-ext-diff", &ctx.base_ref],
        MAX_FULL_DIFF_BYTES,
        "diff",
    )?;
    let mut parsed_files = parse_unified_diff(&diff_out.stdout);
    if diff_out.stdout_truncated {
        if let Some(last) = parsed_files.last_mut() {
            last.truncated = true;
        }
    }
    let mut parsed_map: HashMap<String, ReviewFile> =
        parsed_files.into_iter().map(|f| (f.path.clone(), f)).collect();

    let (mut files, mut seen) = (Vec::new(), HashSet::new());
    for entry in numstat {
        seen.insert(entry.path.clone());
        let origin = classify_origin(ctx.is_worker, &entry.path, entry.old_path.as_deref(), &committed_paths, &status.uncommitted_paths);
        let meta_kind = name_status.get(&entry.path).cloned();
        let file = match parsed_map.remove(&entry.path) {
            Some(parsed) => apply_file_meta(parsed, origin, meta_kind, Some(&entry)),
            None => summary_only_file(entry, origin, meta_kind, diff_out.stdout_truncated),
        };
        files.push(file);
    }

    for (path, parsed) in parsed_map {
        if seen.insert(path.clone()) {
            let origin = classify_origin(ctx.is_worker, &path, parsed.old_path.as_deref(), &committed_paths, &status.uncommitted_paths);
            files.push(apply_file_meta(parsed, origin, name_status.get(&path).cloned(), None));
        }
    }

    for rel_path in &status.untracked {
        if !seen.insert(rel_path.clone()) {
            continue;
        }
        let full_path = ctx.work_dir.join(rel_path);
        if full_path.is_file() && is_path_within(&ctx.work_dir, &full_path) {
            files.push(build_untracked_review_file(rel_path, &full_path)?);
        }
    }

    let (mut total_additions, mut total_deletions, mut any_truncated) = (0u32, 0u32, diff_out.stdout_truncated);
    for f in &files {
        total_additions = total_additions.saturating_add(f.additions);
        total_deletions = total_deletions.saturating_add(f.deletions);
        any_truncated |= f.truncated || !f.diff_loaded;
    }
    let (main_repo_untracked_files, main_repo_untracked_total) = if ctx.is_worker {
        super::merge::list_untracked_files_bounded(Path::new(&ctx.repo_root), 5)
    } else {
        (Vec::new(), 0)
    };

    Ok(ReviewSnapshot {
        target: target.clone(),
        repo_root: ctx.repo_root.clone(),
        work_dir: strip_windows_verbatim_prefix(&ctx.work_dir),
        branch: ctx.branch.clone(),
        base_branch: ctx.base_branch.clone(),
        base_ref: ctx.base_ref.clone(),
        head_commit: ctx.head_commit.clone(),
        commits,
        files,
        total_additions,
        total_deletions,
        has_uncommitted: status.has_uncommitted,
        truncated: any_truncated,
        merged: ctx.merged,
        cleaned: ctx.cleaned,
        main_repo_untracked_files,
        main_repo_untracked_total,
    })
}

fn load_single_file_from_context(ctx: &ReviewContext, rel_path: &str) -> Result<ReviewFile, String> {
    let clean = rel_path.trim();
    if clean.is_empty() || clean.starts_with('-') || clean.contains('\0') {
        return Err(format!("invalid review file path: {rel_path:?}"));
    }
    let status = read_status_porcelain(&ctx.work_dir)?;
    if status.untracked.iter().any(|p| p == clean) {
        let full_path = ctx.work_dir.join(clean);
        if !full_path.is_file() || !is_path_within(&ctx.work_dir, &full_path) {
            return Err(format!("untracked file path is outside repository: {clean}"));
        }
        return build_untracked_review_file(clean, &full_path);
    }

    let committed_paths = if ctx.is_worker {
        read_committed_paths(&ctx.work_dir, &ctx.base_ref).unwrap_or_default()
    } else {
        HashSet::new()
    };
    let name_status = read_name_status(&ctx.work_dir, &ctx.base_ref)?;
    let stat_entry = read_numstat(&ctx.work_dir, &ctx.base_ref)?.into_iter().find(|e| e.path == clean);
    let old_path = stat_entry.as_ref().and_then(|e| e.old_path.clone()).or_else(|| {
        match name_status.get(clean) {
            Some(FileChangeKind::Renamed { from }) => Some(from.clone()),
            _ => None,
        }
    });

    let mut args = vec!["-c", "diff.mnemonicPrefix=false", "diff", "--no-color", "--unified=3", "--no-ext-diff", &ctx.base_ref, "--"];
    if let Some(ref old) = old_path {
        args.push(old.as_str());
    }
    args.push(clean);

    let out = git_ok(&ctx.work_dir, &args, MAX_FULL_DIFF_BYTES, "diff")?;
    let origin = classify_origin(ctx.is_worker, clean, old_path.as_deref(), &committed_paths, &status.uncommitted_paths);
    let mut parsed = parse_unified_diff(&out.stdout);
    let picked = parsed
        .iter()
        .position(|f| f.path == clean)
        .map(|idx| parsed.remove(idx))
        .or_else(|| parsed.into_iter().next());

    if let Some(mut file) = picked {
        if out.stdout_truncated {
            file.truncated = true;
        }
        return Ok(apply_file_meta(file, origin, name_status.get(clean).cloned(), stat_entry.as_ref()));
    }
    if let Some(entry) = stat_entry {
        return Ok(summary_only_file(entry, origin, name_status.get(clean).cloned(), false));
    }
    Err(format!("file has no diff relative to base: {clean}"))
}

fn apply_file_meta(
    mut file: ReviewFile,
    origin: ChangeOrigin,
    meta_kind: Option<FileChangeKind>,
    stat: Option<&NumstatEntry>,
) -> ReviewFile {
    file.origin = origin;
    if let Some(kind) = meta_kind {
        file.kind = kind;
    }
    if let Some(entry) = stat {
        if file.old_path.is_none() {
            file.old_path = entry.old_path.clone();
        }
        file.is_binary |= entry.is_binary;
        if !entry.is_binary {
            file.additions = entry.additions;
            file.deletions = entry.deletions;
        }
    }
    file
}

fn summary_only_file(
    entry: NumstatEntry,
    origin: ChangeOrigin,
    meta_kind: Option<FileChangeKind>,
    full_diff_truncated: bool,
) -> ReviewFile {
    let kind = meta_kind.unwrap_or_else(|| match &entry.old_path {
        Some(from) => FileChangeKind::Renamed { from: from.clone() },
        None => FileChangeKind::Modified,
    });
    ReviewFile {
        path: entry.path,
        old_path: entry.old_path,
        kind,
        origin,
        additions: entry.additions,
        deletions: entry.deletions,
        is_binary: entry.is_binary,
        truncated: full_diff_truncated,
        diff_loaded: !full_diff_truncated || entry.is_binary,
        hunks: Vec::new(),
    }
}

fn build_untracked_review_file(rel_path: &str, full_path: &Path) -> Result<ReviewFile, String> {
    let preview = read_untracked_bounded(full_path)?;
    if preview.is_binary {
        return Ok(ReviewFile {
            path: rel_path.to_string(),
            old_path: None,
            kind: FileChangeKind::Untracked,
            origin: ChangeOrigin::Uncommitted,
            additions: 0,
            deletions: 0,
            is_binary: true,
            truncated: false,
            diff_loaded: true,
            hunks: Vec::new(),
        });
    }
    let count = preview.lines.len() as u32;
    let hunks = if preview.lines.is_empty() {
        Vec::new()
    } else {
        let lines = preview
            .lines
            .into_iter()
            .enumerate()
            .map(|(idx, text)| ReviewLine {
                kind: DiffLineKind::Add,
                old_line: None,
                new_line: Some((idx + 1) as u32),
                text,
            })
            .collect();
        vec![ReviewHunk {
            header: format!("@@ -0,0 +1,{count} @@"),
            old_start: 0,
            old_count: 0,
            new_start: 1,
            new_count: count,
            lines,
        }]
    };
    Ok(ReviewFile {
        path: rel_path.to_string(),
        old_path: None,
        kind: FileChangeKind::Untracked,
        origin: ChangeOrigin::Uncommitted,
        additions: count,
        deletions: 0,
        is_binary: false,
        truncated: preview.truncated,
        diff_loaded: true,
        hunks,
    })
}

fn classify_origin(
    is_worker: bool,
    path: &str,
    old_path: Option<&str>,
    committed: &HashSet<String>,
    uncommitted: &HashSet<String>,
) -> ChangeOrigin {
    if !is_worker {
        return ChangeOrigin::Uncommitted;
    }
    let in_c = committed.contains(path) || old_path.is_some_and(|p| committed.contains(p));
    let in_u = uncommitted.contains(path) || old_path.is_some_and(|p| uncommitted.contains(p));
    match (in_c, in_u) {
        (true, true) => ChangeOrigin::Both,
        (true, false) => ChangeOrigin::Committed,
        (false, _) => ChangeOrigin::Uncommitted,
    }
}

struct StatusSummary {
    has_uncommitted: bool,
    untracked: Vec<String>,
    uncommitted_paths: HashSet<String>,
}

fn read_status_porcelain(cwd: &Path) -> Result<StatusSummary, String> {
    let out = git_ok(cwd, &["status", "--porcelain=v1", "-z", "-uall"], MAX_META_BYTES, "status")?;
    let tokens = split_nul_tokens(&out.stdout);
    let (mut untracked, mut uncommitted_paths, mut has_uncommitted) = (Vec::new(), HashSet::new(), false);
    let mut i = 0usize;
    while i < tokens.len() {
        let entry = &tokens[i];
        if entry.len() >= 4 {
            let (x, y) = (entry.as_bytes()[0] as char, entry.as_bytes()[1] as char);
            if !(x == '!' && y == '!') {
                let path = entry[3..].to_string();
                has_uncommitted = true;
                if x == '?' && y == '?' {
                    untracked.push(path.clone());
                } else if matches!(x, 'R' | 'C') || matches!(y, 'R' | 'C') {
                    if let Some(orig) = tokens.get(i + 1) {
                        uncommitted_paths.insert(orig.clone());
                        i += 1;
                    }
                }
                uncommitted_paths.insert(path);
            }
        }
        i += 1;
    }
    Ok(StatusSummary { has_uncommitted, untracked, uncommitted_paths })
}

struct NumstatEntry {
    path: String,
    old_path: Option<String>,
    additions: u32,
    deletions: u32,
    is_binary: bool,
}

fn read_numstat(cwd: &Path, base_ref: &str) -> Result<Vec<NumstatEntry>, String> {
    let out = git_ok(cwd, &["-c", "diff.mnemonicPrefix=false", "diff", "--numstat", "-z", base_ref], MAX_META_BYTES, "diff --numstat")?;
    let tokens = split_nul_tokens(&out.stdout);
    let (mut entries, mut i) = (Vec::new(), 0usize);
    while i < tokens.len() {
        let mut parts = tokens[i].splitn(3, '\t');
        if let (Some(add_s), Some(del_s), Some(path_s)) = (parts.next(), parts.next(), parts.next()) {
            let is_binary = add_s == "-" && del_s == "-";
            let additions = if is_binary { 0 } else { add_s.parse().unwrap_or(0) };
            let deletions = if is_binary { 0 } else { del_s.parse().unwrap_or(0) };
            if path_s.is_empty() {
                if let (Some(old_p), Some(new_p)) = (tokens.get(i + 1), tokens.get(i + 2)) {
                    entries.push(NumstatEntry { path: new_p.clone(), old_path: Some(old_p.clone()), additions, deletions, is_binary });
                    i += 3;
                    continue;
                }
            } else {
                entries.push(NumstatEntry { path: path_s.to_string(), old_path: None, additions, deletions, is_binary });
            }
        }
        i += 1;
    }
    Ok(entries)
}

fn read_name_status(cwd: &Path, base_ref: &str) -> Result<BTreeMap<String, FileChangeKind>, String> {
    let out = git_ok(cwd, &["-c", "diff.mnemonicPrefix=false", "diff", "--name-status", "-z", base_ref], MAX_META_BYTES, "diff --name-status")?;
    let tokens = split_nul_tokens(&out.stdout);
    let (mut map, mut i) = (BTreeMap::new(), 0usize);
    while i < tokens.len() {
        match tokens[i].as_bytes().first().copied().map(char::from) {
            Some('R' | 'C') if i + 2 < tokens.len() => {
                map.insert(tokens[i + 2].clone(), FileChangeKind::Renamed { from: tokens[i + 1].clone() });
                i += 3;
            }
            Some(c) if i + 1 < tokens.len() => {
                let kind = match c {
                    'A' => FileChangeKind::Added,
                    'D' => FileChangeKind::Deleted,
                    'T' => FileChangeKind::TypeChanged,
                    _ => FileChangeKind::Modified,
                };
                map.insert(tokens[i + 1].clone(), kind);
                i += 2;
            }
            _ => i += 1,
        }
    }
    Ok(map)
}

fn read_commits(cwd: &Path, base_ref: &str) -> Result<Vec<ReviewCommit>, String> {
    let range = format!("{base_ref}..HEAD");
    let out = git_ok(cwd, &["log", "--format=%H%x1f%h%x1f%s%x1f%ct", &range], MAX_META_BYTES, "log")?;
    let mut commits = Vec::new();
    for line in out.stdout_lossy().lines() {
        let mut fields = line.trim_end_matches('\r').split('\x1f');
        if let (Some(sha), Some(short_sha), Some(subject)) = (fields.next(), fields.next(), fields.next()) {
            let timestamp = fields.next().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
            commits.push(ReviewCommit {
                sha: sha.to_string(),
                short_sha: short_sha.to_string(),
                subject: subject.to_string(),
                timestamp,
            });
        }
    }
    Ok(commits)
}

fn read_committed_paths(cwd: &Path, base_ref: &str) -> Result<HashSet<String>, String> {
    let range = format!("{base_ref}..HEAD");
    let out = git_ok(cwd, &["-c", "diff.mnemonicPrefix=false", "diff", "--name-only", "-z", &range], MAX_META_BYTES, "diff --name-only")?;
    Ok(split_nul_tokens(&out.stdout).into_iter().collect())
}

fn git_ok(cwd: &Path, args: &[&str], max_bytes: usize, label: &str) -> Result<GitCommandOutput, String> {
    let out = run_git_bounded(cwd, args, GIT_REVIEW_TIMEOUT, max_bytes)?;
    if !out.success {
        return Err(out.error_detail(label));
    }
    Ok(out)
}

fn git_trimmed_opt(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = run_git_bounded(cwd, args, GIT_REVIEW_TIMEOUT, MAX_META_BYTES).ok()?;
    let text = out.success.then(|| out.stdout_lossy().trim().to_string())?;
    (!text.is_empty()).then_some(text)
}

pub(crate) fn split_nul_tokens(raw: &[u8]) -> Vec<String> {
    let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed.split(|&b| b == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
}
