//! Virtual-scrolled code review surface with inline comments, worker feedback
//! loop, and transactional worktree merge panel.

pub mod comments;
pub mod merge_panel;
pub mod model;
pub mod rows;
pub mod view;

#[cfg(test)]
mod tests;

pub use comments::{
    extract_excerpt, format_line_span, line_anchor, CommentAnchor, CommentDraftEditor,
    FeedbackBanner, FeedbackBannerKind,
};
pub use merge_panel::{format_file_list_with_more, short_commit_sha, MergePanelState};
pub use model::*;
pub use view::{ReviewView, ReviewViewEvent};

use mt_core::orchestration::WorkerRecord;
use mt_core::review::{MergeOutcome, ReviewFile, ReviewSnapshot, ReviewTarget};

/// Background review loader and action results sent from tokio back to the GPUI thread.
#[derive(Debug, Clone, PartialEq)]
pub enum ReviewOutcome {
    Snapshot {
        target: ReviewTarget,
        request_id: u64,
        result: Result<ReviewSnapshot, String>,
    },
    SingleFile {
        target: ReviewTarget,
        path: String,
        result: Result<ReviewFile, String>,
    },
    FeedbackSent {
        target: ReviewTarget,
        comment_count: usize,
        clear_comments: bool,
        result: Result<WorkerRecord, String>,
    },
    MergeFinished {
        target: ReviewTarget,
        result: Result<MergeOutcome, String>,
    },
    CleanFinished {
        target: ReviewTarget,
        result: Result<WorkerRecord, String>,
    },
}
