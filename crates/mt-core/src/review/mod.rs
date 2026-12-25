//! Bounded, UI-agnostic code review engine and transactional worktree merge.

pub mod diff_parse;
pub mod merge;
pub mod prompt;
pub mod snapshot;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod merge_tests;

use serde::{Deserialize, Serialize};

pub use diff_parse::{parse_unified_diff, MAX_FILE_DIFF_BYTES, MAX_FILE_DIFF_LINES};
pub use merge::{merge_worktree, merge_worktree as merge_worktree_into_base, merge_worktree_with_service};
pub use prompt::{
    format_conflict_prompt, format_review_prompt, format_review_prompt as format_review_feedback,
};
pub use snapshot::{
    load_review_snapshot, load_single_file_diff, load_worker_review_snapshot,
    load_worker_single_file_diff,
};

/// Marker substring in `worktree_clean` refusal errors that mean the worktree has
/// uncommitted changes or unmerged new commits (safe to retry with `force=true` only
/// after explicit user confirmation). Path/active-worker errors never use this marker.
pub const WORKTREE_CLEAN_UNSAFE_ERR_MARKER: &str = "WORKTREE_CLEAN_UNSAFE_TO_DELETE";

/// What repository/worktree is being reviewed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewTarget {
    Worker { worker_id: String },
    Workspace { cwd: String, session_id: String },
}

/// Summary of one commit in `base..HEAD`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCommit {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub timestamp: i64,
}

/// High-level change category for a file in a review snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileChangeKind {
    Modified,
    Added,
    Deleted,
    Renamed { from: String },
    Untracked,
    TypeChanged,
}

/// Where a file's changes live relative to the review base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeOrigin { Committed, Uncommitted, Both }

/// Classification of one line inside a unified diff hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind { Context, Add, Del, NoNewline }

/// Single diff line with exact old/new line coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewLine {
    pub kind: DiffLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub text: String,
}

/// Parsed unified diff hunk (`@@ -a,b +c,d @@`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewHunk {
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<ReviewLine>,
}

/// Per-file summary and optional parsed hunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFile {
    pub path: String,
    pub old_path: Option<String>,
    pub kind: FileChangeKind,
    pub origin: ChangeOrigin,
    pub additions: u32,
    pub deletions: u32,
    pub is_binary: bool,
    pub truncated: bool,
    pub diff_loaded: bool,
    pub hunks: Vec<ReviewHunk>,
}

/// Complete bounded review snapshot for a worker worktree or workspace directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSnapshot {
    pub target: ReviewTarget,
    pub repo_root: String,
    pub work_dir: String,
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub base_ref: String,
    pub head_commit: Option<String>,
    pub commits: Vec<ReviewCommit>,
    pub files: Vec<ReviewFile>,
    pub total_additions: u32,
    pub total_deletions: u32,
    pub has_uncommitted: bool,
    pub truncated: bool,
    pub merged: bool,
    pub cleaned: bool,
    #[serde(default)]
    pub main_repo_untracked_files: Vec<String>,
    #[serde(default)]
    pub main_repo_untracked_total: usize,
}

/// Which side of a diff line a review comment anchors to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSide { Old, New }

/// One inline review comment attached to a line or contiguous range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComment {
    pub id: String,
    pub path: String,
    pub side: LineSide,
    pub start_line: u32,
    pub end_line: u32,
    pub excerpt: String,
    pub body: String,
}

/// Strategy used to land a worker worktree back into the main repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeStrategy { MergeNoFf, SquashMerge, CherryPick }

/// Parameters for [`merge_worktree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeMergeRequest {
    pub worker_id: String,
    pub strategy: MergeStrategy,
    pub auto_clean: bool,
    pub allow_branch_mismatch: bool,
    #[serde(default)]
    pub commit_message: Option<String>,
}

/// Structured outcome of a transactional worktree merge attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum MergeOutcome {
    Merged {
        strategy: MergeStrategy,
        commit: String,
        commit_count: usize,
        auto_committed: bool,
        cleaned: bool,
        message: String,
        #[serde(default)]
        warning: Option<String>,
    },
    NothingToMerge { message: String },
    DirtyMainRepo {
        files: Vec<String>,
        #[serde(default)]
        total: usize,
        message: String,
    },
    BranchMismatch { expected: String, actual: String, message: String },
    RepoMergeInProgress { state: String, message: String },
    Conflicts { files: Vec<String>, message: String },
}
