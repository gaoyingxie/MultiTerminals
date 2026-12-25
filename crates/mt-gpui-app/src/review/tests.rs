//! Headless unit tests for the review state machine and Worker Overlay mode transitions.

use mt_core::orchestration::{WorkerRecord, WorkerStatus, WorkerUsage, WorkerWorktree};
use mt_core::review::{
    ChangeOrigin, DiffLineKind, FileChangeKind, ReviewCommit, ReviewFile, ReviewHunk, ReviewLine,
    ReviewSnapshot, ReviewTarget,
};

use crate::orchestration_ui::{OrchestrationUi, OrchestrationUiAction, WorkerOverlayMode};

use super::model::{
    file_change_badge, format_commit_banner, format_file_path, format_snapshot_time_utc,
    is_not_git_repository_error, middle_ellipsis_path, origin_label, FeedbackSendDecision,
    FlatReviewRow, ReviewViewState,
};

fn worker_target(id: &str) -> ReviewTarget {
    ReviewTarget::Worker {
        worker_id: id.to_string(),
    }
}

fn sample_line(kind: DiffLineKind, old_line: Option<u32>, new_line: Option<u32>, text: &str) -> ReviewLine {
    ReviewLine {
        kind,
        old_line,
        new_line,
        text: text.to_string(),
    }
}

fn sample_text_file(path: &str, truncated: bool) -> ReviewFile {
    ReviewFile {
        path: path.to_string(),
        old_path: None,
        kind: FileChangeKind::Modified,
        origin: ChangeOrigin::Both,
        additions: 1,
        deletions: 1,
        is_binary: false,
        truncated,
        diff_loaded: true,
        hunks: vec![ReviewHunk {
            header: "@@ -1,2 +1,2 @@ fn main()".to_string(),
            old_start: 1,
            old_count: 2,
            new_start: 1,
            new_count: 2,
            lines: vec![
                sample_line(DiffLineKind::Context, Some(1), Some(1), "fn main() {"),
                sample_line(DiffLineKind::Del, Some(2), None, "    old();"),
                sample_line(DiffLineKind::Add, None, Some(2), "    new();"),
            ],
        }],
    }
}

fn sample_binary_file(path: &str) -> ReviewFile {
    ReviewFile {
        path: path.to_string(),
        old_path: None,
        kind: FileChangeKind::Added,
        origin: ChangeOrigin::Uncommitted,
        additions: 0,
        deletions: 0,
        is_binary: true,
        truncated: false,
        diff_loaded: true,
        hunks: Vec::new(),
    }
}

fn sample_snapshot(files: Vec<ReviewFile>, commits: Vec<ReviewCommit>, has_uncommitted: bool) -> ReviewSnapshot {
    let total_additions = files.iter().map(|f| f.additions).sum();
    let total_deletions = files.iter().map(|f| f.deletions).sum();
    let truncated = files.iter().any(|f| f.truncated || !f.diff_loaded);
    ReviewSnapshot {
        target: worker_target("wrk-1"),
        repo_root: "C:\\repo".to_string(),
        work_dir: "C:\\repo\\.worktrees\\wrk-1".to_string(),
        branch: Some("mt/wrk-1".to_string()),
        base_branch: Some("main".to_string()),
        base_ref: "0123456789abcdef".to_string(),
        head_commit: Some("fedcba9876543210".to_string()),
        commits,
        files,
        total_additions,
        total_deletions,
        has_uncommitted,
        truncated,
        merged: false,
        cleaned: false,
        main_repo_untracked_files: Vec::new(),
        main_repo_untracked_total: 0,
    }
}

fn sample_commit(short: &str, subject: &str) -> ReviewCommit {
    ReviewCommit {
        sha: format!("{short}000000000000"),
        short_sha: short.to_string(),
        subject: subject.to_string(),
        timestamp: 1_700_000_000,
    }
}

fn worker_record(id: &str, worktree: Option<WorkerWorktree>) -> WorkerRecord {
    WorkerRecord {
        id: id.to_string(),
        parent_session_id: "sess-parent".to_string(),
        tab_id: id.to_string(),
        session_id: format!("sess-{id}"),
        title: format!("Worker {id}"),
        task: "Implement review".to_string(),
        agent: "pi".to_string(),
        cwd: "C:\\repo".to_string(),
        provider: Some("codemaker".to_string()),
        model: Some("gemini-4-neon".to_string()),
        effort: None,
        permission: "default".to_string(),
        send_key: None,
        status: WorkerStatus::Completed,
        created_at: 100,
        updated_at: 200,
        started_at: 100,
        finished_at: Some(200),
        duration_ms: 100,
        timeout_secs: 600,
        last_activity_at: 200,
        stalled: false,
        usage: WorkerUsage::default(),
        summary: Some("Done".to_string()),
        artifacts: Vec::new(),
        pending_question: None,
        depth: 1,
        waiting_approval: false,
        approval_tool: None,
        worktree,
        run_id: None,
        task_id: None,
        bot_item_id: None,
        stop_reason: None,
    }
}

fn live_worktree(cleaned: bool) -> WorkerWorktree {
    WorkerWorktree {
        repo_root: "C:\\repo".to_string(),
        path: "C:\\repo\\.worktrees\\wrk-1".to_string(),
        branch: "mt/wrk-1".to_string(),
        base_branch: Some("main".to_string()),
        base_commit: "abc12345".to_string(),
        merged: false,
        cleaned,
    }
}

#[test]
fn apply_snapshot_selects_first_file_and_flattens_rows() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    state.begin_loading();
    assert!(state.loading);

    let snap = sample_snapshot(
        vec![sample_text_file("src/a.rs", false), sample_text_file("src/b.rs", false)],
        vec![sample_commit("a1b2c3d", "feat: add review")],
        true,
    );
    state.apply_snapshot(snap);

    assert!(!state.loading);
    assert!(state.error.is_none());
    assert_eq!(state.selected_file, 0);
    assert_eq!(
        state.rows,
        vec![
            FlatReviewRow::CommitBanner {
                commit_count: 1,
                has_uncommitted: true,
            },
            FlatReviewRow::FileHeader { file_idx: 0 },
            FlatReviewRow::HunkHeader {
                file_idx: 0,
                hunk_idx: 0,
            },
            FlatReviewRow::DiffLine {
                file_idx: 0,
                hunk_idx: 0,
                line_idx: 0,
            },
            FlatReviewRow::DiffLine {
                file_idx: 0,
                hunk_idx: 0,
                line_idx: 1,
            },
            FlatReviewRow::DiffLine {
                file_idx: 0,
                hunk_idx: 0,
                line_idx: 2,
            },
        ]
    );
}

#[test]
fn select_file_switches_selection_and_guards_bounds() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    // Empty/no snapshot selection is a safe no-op.
    assert!(!state.select_file(0));
    assert!(!state.select_file(5));

    let snap = sample_snapshot(
        vec![sample_text_file("src/a.rs", false), sample_binary_file("assets/logo.png")],
        Vec::new(),
        true,
    );
    state.apply_snapshot(snap);

    // Same index is a no-op; out-of-bounds is rejected without panic.
    assert!(!state.select_file(0));
    assert!(!state.select_file(2));
    assert!(!state.select_file(99));

    // Selecting binary file rebuilds rows with BinaryNotice.
    assert!(state.select_file(1));
    assert_eq!(state.selected_file, 1);
    assert_eq!(
        state.rows,
        vec![
            FlatReviewRow::CommitBanner {
                commit_count: 0,
                has_uncommitted: true,
            },
            FlatReviewRow::FileHeader { file_idx: 1 },
            FlatReviewRow::BinaryNotice { file_idx: 1 },
        ]
    );
}

#[test]
fn empty_snapshot_has_zero_rows_and_reset_selection() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    state.apply_snapshot(sample_snapshot(Vec::new(), Vec::new(), false));
    assert_eq!(state.selected_file, 0);
    assert!(state.selected_file_record().is_none());
    assert!(state.rows.is_empty());
}

#[test]
fn truncated_notice_and_apply_single_file_rebuilds_rows() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    let summary_only = ReviewFile {
        path: "src/large.rs".to_string(),
        old_path: None,
        kind: FileChangeKind::Modified,
        origin: ChangeOrigin::Committed,
        additions: 500,
        deletions: 20,
        is_binary: false,
        truncated: true,
        diff_loaded: false,
        hunks: Vec::new(),
    };
    state.apply_snapshot(sample_snapshot(
        vec![summary_only],
        vec![sample_commit("1234567", "big refactor")],
        false,
    ));

    assert_eq!(
        state.rows,
        vec![
            FlatReviewRow::CommitBanner {
                commit_count: 1,
                has_uncommitted: false,
            },
            FlatReviewRow::FileHeader { file_idx: 0 },
            FlatReviewRow::TruncatedNotice { file_idx: 0 },
        ]
    );

    state.begin_single_file_loading("src/large.rs");
    assert!(state.is_loading_file("src/large.rs"));

    // Replacing with full loaded diff clears loading state and removes TruncatedNotice.
    let full = sample_text_file("src/large.rs", false);
    assert!(state.apply_single_file(full));
    assert!(!state.is_loading_file("src/large.rs"));
    assert!(state.snapshot.as_ref().is_some_and(|s| !s.truncated));
    assert!(!state
        .rows
        .iter()
        .any(|r| matches!(r, FlatReviewRow::TruncatedNotice { .. })));
    assert_eq!(
        state
            .rows
            .iter()
            .filter(|r| matches!(r, FlatReviewRow::DiffLine { .. }))
            .count(),
        3
    );

    // Unknown file path is ignored gracefully.
    assert!(!state.apply_single_file(sample_text_file("src/missing.rs", false)));

    // Error clears single_file_loading and surfaces error text.
    state.begin_single_file_loading("src/large.rs");
    state.apply_single_file_error("src/large.rs", "git diff timed out");
    assert!(!state.is_loading_file("src/large.rs"));
    assert_eq!(state.error.as_deref(), Some("git diff timed out"));
}

#[test]
fn apply_snapshot_preserves_selected_path_and_set_target_resets_state() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    state.apply_snapshot(sample_snapshot(
        vec![sample_text_file("src/a.rs", false), sample_text_file("src/b.rs", false)],
        Vec::new(),
        true,
    ));
    assert!(state.select_file(1));

    // Refresh keeps `src/b.rs` selected even if file order shifted.
    state.apply_snapshot(sample_snapshot(
        vec![sample_text_file("src/b.rs", false), sample_text_file("src/a.rs", false)],
        Vec::new(),
        true,
    ));
    assert_eq!(state.selected_file, 0);
    assert_eq!(state.selected_file_record().map(|f| f.path.as_str()), Some("src/b.rs"));

    // Switching target clears previous snapshot and rows.
    assert!(!state.set_target(worker_target("wrk-1")));
    assert!(state.set_target(worker_target("wrk-2")));
    assert!(state.snapshot.is_none());
    assert!(state.rows.is_empty());
    assert_eq!(state.selected_file, 0);
}

#[test]
fn formatting_helpers_cover_badges_origins_and_renames() {
    assert_eq!(file_change_badge(&FileChangeKind::Modified), "M");
    assert_eq!(file_change_badge(&FileChangeKind::Added), "A");
    assert_eq!(file_change_badge(&FileChangeKind::Deleted), "D");
    assert_eq!(
        file_change_badge(&FileChangeKind::Renamed {
            from: "old.rs".into()
        }),
        "R"
    );
    assert_eq!(file_change_badge(&FileChangeKind::Untracked), "?");
    assert_eq!(file_change_badge(&FileChangeKind::TypeChanged), "T");

    assert_eq!(origin_label(ChangeOrigin::Committed), "Committed");
    assert_eq!(origin_label(ChangeOrigin::Uncommitted), "Uncommitted");
    assert_eq!(origin_label(ChangeOrigin::Both), "Committed + Uncommitted");

    let mut renamed = sample_text_file("src/new.rs", false);
    renamed.kind = FileChangeKind::Renamed {
        from: "src/old.rs".to_string(),
    };
    assert_eq!(format_file_path(&renamed), "src/old.rs → src/new.rs");

    assert_eq!(format_commit_banner(1, false), "1 commit ahead of base");
    assert_eq!(
        format_commit_banner(2, true),
        "2 commits ahead of base · Uncommitted changes present"
    );
    assert_eq!(
        format_commit_banner(0, true),
        "Uncommitted working tree changes"
    );
}

#[test]
fn worker_overlay_chat_review_mode_switching_and_esc_hierarchy() {
    let mut ui = OrchestrationUi::default();
    ui.apply_workers_snapshot(vec![
        worker_record("wrk-live", Some(live_worktree(false))),
        worker_record("wrk-cleaned", Some(live_worktree(true))),
        worker_record("wrk-plain", None),
    ]);

    // Opening a worker starts in Chat mode.
    assert_eq!(
        ui.request_open_worker("wrk-live"),
        Some(OrchestrationUiAction::OpenWorker {
            worker_id: "wrk-live".to_string()
        })
    );
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Chat);
    assert!(ui.active_worker_has_review());

    // Live worktree can toggle between Review and Chat.
    assert_eq!(
        ui.request_set_worker_overlay_mode(WorkerOverlayMode::Review),
        Some(OrchestrationUiAction::SetWorkerOverlayMode {
            worker_id: "wrk-live".to_string(),
            mode: WorkerOverlayMode::Review,
        })
    );
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Review);

    assert_eq!(
        ui.request_set_worker_overlay_mode(WorkerOverlayMode::Chat),
        Some(OrchestrationUiAction::SetWorkerOverlayMode {
            worker_id: "wrk-live".to_string(),
            mode: WorkerOverlayMode::Chat,
        })
    );
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Chat);

    // Workers with cleaned or missing worktrees cannot switch into Review mode.
    assert!(ui.request_open_worker("wrk-cleaned").is_some());
    assert!(!ui.active_worker_has_review());
    assert!(ui
        .request_set_worker_overlay_mode(WorkerOverlayMode::Review)
        .is_none());
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Chat);
    assert!(ui.request_open_worker_review("wrk-cleaned").is_none());
    assert!(ui.request_open_worker_review("wrk-plain").is_none());

    // Entry B: Summary Overlay -> Review opens Worker Overlay in Review mode while
    // preserving Summary underneath; Esc unwinds Worker Overlay first, then Summary.
    ui.request_close_worker();
    ui.request_open_summary("sess-parent");
    assert_eq!(ui.summary_session_id(), Some("sess-parent"));

    assert_eq!(
        ui.perform_action(&OrchestrationUiAction::OpenWorkerReview {
            worker_id: "wrk-live".to_string()
        }),
        vec![OrchestrationUiAction::OpenWorkerReview {
            worker_id: "wrk-live".to_string()
        }]
    );
    assert_eq!(ui.active_worker_id(), Some("wrk-live"));
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Review);
    assert_eq!(ui.summary_session_id(), Some("sess-parent"));

    // Esc in Worker Overlay Review mode dismisses inline review panels first
    // (comment editor -> merge panel), then closes Worker Overlay, then Summary.
    let mut review_state = ReviewViewState::new(worker_target("wrk-live"));
    review_state.apply_snapshot(sample_snapshot(
        vec![sample_text_file("src/a.rs", false)],
        vec![],
        true,
    ));
    review_state.open_merge_panel();
    review_state.open_comment_for_line(0, 0, 2, false);

    // 1st Esc: closes comment editor, leaving merge panel and Worker Overlay open.
    assert!(review_state.dismiss_inline_panel());
    assert!(review_state.editor.is_none());
    assert!(review_state.merge.open);
    assert_eq!(ui.active_worker_id(), Some("wrk-live"));

    // 2nd Esc: closes merge panel, leaving Worker Overlay open.
    assert!(review_state.dismiss_inline_panel());
    assert!(!review_state.merge.open);
    assert_eq!(ui.active_worker_id(), Some("wrk-live"));

    // 3rd Esc: no inline panel left -> closes Worker Overlay and resets mode to Chat; Summary stays open.
    assert!(!review_state.dismiss_inline_panel());
    assert_eq!(ui.request_cancel(), Some(OrchestrationUiAction::CloseWorker));
    assert_eq!(ui.active_worker_id(), None);
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Chat);
    assert_eq!(ui.summary_session_id(), Some("sess-parent"));

    // 4th Esc: closes Summary Overlay.
    assert_eq!(
        ui.request_cancel(),
        Some(OrchestrationUiAction::CloseSummary)
    );
    assert!(!ui.overlay_open());

    // Cleaning an active worker's worktree falls back from Review to Chat.
    assert!(ui.request_open_worker_review("wrk-live").is_some());
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Review);
    ui.apply_clean_result(
        "wrk-live",
        true,
        Ok(worker_record("wrk-live", Some(live_worktree(true)))),
    );
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Chat);
    assert!(!ui.active_worker_has_review());
}

#[test]
fn inline_comments_crud_range_and_row_interleaving() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    let mut f1 = sample_text_file("src/a.rs", false);
    f1.hunks[0]
        .lines
        .push(sample_line(DiffLineKind::NoNewline, None, None, "\\ No newline at end of file"));
    let f2 = sample_text_file("src/b.rs", false);
    state.apply_snapshot(sample_snapshot(vec![f1, f2], vec![], true));

    // Clicking a NoNewline row does not open a comment editor.
    assert!(state.open_comment_for_line(0, 0, 3, false).is_none());
    assert!(state.editor.is_none());

    // Clicking deletion line anchors on LineSide::Old line 2.
    assert_eq!(state.open_comment_for_line(0, 0, 1, false), Some(String::new()));
    let ed = state.editor.as_ref().expect("editor opened on del line");
    assert_eq!(ed.anchor.side, mt_core::review::LineSide::Old);
    assert_eq!(ed.anchor.start_line, 2);
    assert_eq!(ed.anchor.end_line, 2);
    assert_eq!(ed.excerpt, "    old();");
    assert!(state.rows.contains(&FlatReviewRow::CommentEditor));

    // Empty comment is rejected with inline validation error.
    state.set_editor_body("   ");
    assert!(state.save_comment_draft().is_err());
    assert!(state.editor.as_ref().is_some_and(|e| e.error.is_some()));

    // Valid body saves and replaces CommentEditor with CommentCard immediately after Del line.
    state.set_editor_body("Keep old fallback for compatibility");
    let saved = state.save_comment_draft().expect("save comment");
    assert_eq!(state.comment_count(), 1);
    assert_eq!(state.comment_count_for_path("src/a.rs"), 1);
    assert_eq!(state.comment_count_for_path("src/b.rs"), 0);
    assert!(state.editor.is_none());
    let del_pos = state
        .rows
        .iter()
        .position(|r| {
            matches!(
                r,
                FlatReviewRow::DiffLine {
                    file_idx: 0,
                    hunk_idx: 0,
                    line_idx: 1
                }
            )
        })
        .expect("del line row");
    assert_eq!(
        state.rows.get(del_pos + 1),
        Some(&FlatReviewRow::CommentCard { comment_idx: 0 })
    );

    // Shift+click extends a new-side range from L1 to L2 and collects both lines in excerpt.
    assert_eq!(state.open_comment_for_line(0, 0, 0, false), Some(String::new()));
    assert_eq!(state.open_comment_for_line(0, 0, 2, true), Some(String::new()));
    let range_ed = state.editor.as_ref().expect("range editor");
    assert_eq!(range_ed.anchor.side, mt_core::review::LineSide::New);
    assert_eq!(range_ed.anchor.start_line, 1);
    assert_eq!(range_ed.anchor.end_line, 2);
    assert!(range_ed.excerpt.contains("fn main() {"));
    assert!(range_ed.excerpt.contains("    new();"));
    state.set_editor_body("Extract helper");
    let range_saved = state.save_comment_draft().expect("save range comment");
    assert_eq!(state.comment_count_for_path("src/a.rs"), 2);

    // Editing an existing comment replaces its card with CommentEditor (no duplicate card).
    let existing_body = state
        .open_comment_for_edit(&saved.id)
        .expect("open edit for saved comment");
    assert_eq!(existing_body, "Keep old fallback for compatibility");
    assert!(!state.rows.contains(&FlatReviewRow::CommentCard { comment_idx: 0 }));
    assert!(state.rows.contains(&FlatReviewRow::CommentEditor));
    state.set_editor_body("Updated guidance");
    let updated = state.save_comment_draft().expect("update comment");
    assert_eq!(updated.id, saved.id);
    assert_eq!(updated.body, "Updated guidance");
    assert_eq!(state.comment_count(), 2);

    // Deleting removes the comment and rebuilds rows cleanly.
    assert!(state.delete_comment(&range_saved.id));
    assert_eq!(state.comment_count_for_path("src/a.rs"), 1);
    assert!(!state.delete_comment("missing-id"));

    // Refreshing with a hunk that no longer contains L2 still retains the comment via fallback row.
    let mut shifted = sample_text_file("src/a.rs", false);
    shifted.hunks[0].lines = vec![sample_line(
        DiffLineKind::Add,
        None,
        Some(99),
        "    shifted();",
    )];
    state.apply_snapshot(sample_snapshot(vec![shifted], vec![], true));
    assert!(state
        .rows
        .contains(&FlatReviewRow::CommentCard { comment_idx: 0 }));
}

#[test]
fn send_feedback_formatting_and_state_transitions() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    state.apply_snapshot(sample_snapshot(
        vec![sample_text_file("src/lib.rs", false)],
        vec![],
        true,
    ));

    // Disabled when there are no comments.
    assert!(!state.can_send_feedback());
    assert!(state.begin_sending_feedback().is_none());

    // Draft one inline comment.
    state.open_comment_for_line(0, 0, 2, false);
    state.set_editor_body("Handle empty input safely");
    state.save_comment_draft().expect("save comment");
    assert!(state.can_send_feedback());

    // Begin send and verify formatted Markdown payload via mt_core::review::format_review_feedback.
    let (target, comments) = state.begin_sending_feedback().expect("begin send");
    assert!(state.sending_feedback);
    assert!(!state.can_send_feedback());
    let formatted = mt_core::review::format_review_feedback(&target, &comments, None);
    assert!(formatted.contains("wrk-1"));
    assert!(formatted.contains("src/lib.rs:L2"));
    assert!(!formatted.contains("L2-L2"));
    assert!(formatted.contains("Handle empty input safely"));

    // Delivery failure preserves drafted comments and surfaces explicit error banner.
    state.apply_feedback_error("cannot send to worker in Cancelled state");
    assert!(!state.sending_feedback);
    assert_eq!(state.comment_count(), 1);
    let err_banner = state.feedback_banner.as_ref().expect("error banner");
    assert_eq!(err_banner.kind, super::FeedbackBannerKind::Error);
    assert!(err_banner.message.contains("Cancelled"));
    assert!(err_banner.worker_id_for_chat.is_none());

    // Retry succeeds -> clears drafted comments and offers Switch to Chat.
    assert!(state.begin_sending_feedback().is_some());
    state.apply_feedback_sent(1, true, Some("Worker 1"));
    assert!(!state.sending_feedback);
    assert_eq!(state.comment_count(), 0);
    let ok_banner = state.feedback_banner.as_ref().expect("success banner");
    assert_eq!(ok_banner.kind, super::FeedbackBannerKind::Success);
    assert!(ok_banner.message.contains("Sent 1 review comment to Worker 1."));
    assert_eq!(ok_banner.worker_id_for_chat.as_deref(), Some("wrk-1"));

    // Conflict feedback delivery does not wipe inline draft comments.
    state.open_comment_for_line(0, 0, 2, false);
    state.set_editor_body("Keep this draft");
    state.save_comment_draft().expect("save draft");
    assert!(state.begin_sending_conflict_feedback());
    state.apply_feedback_sent(2, false, Some("Worker 1"));
    assert_eq!(state.comment_count(), 1);

    // Workspace target disables worker feedback send.
    state.set_target(ReviewTarget::Workspace {
        cwd: "C:\\repo".into(),
        session_id: "sess-1".into(),
    });
    assert!(!state.can_send_feedback());
}

#[test]
fn merge_panel_state_machine_outcomes_and_cleanup() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    assert!(!state.can_open_merge_panel());

    state.apply_snapshot(sample_snapshot(
        vec![sample_text_file("src/main.rs", false)],
        vec![sample_commit("1234567", "feat: worker change")],
        true,
    ));
    assert!(state.can_open_merge_panel());
    assert!(state.toggle_merge_panel());
    assert!(state.merge.open);

    // Strategy selection + optional commit message normalization.
    state.set_merge_strategy(mt_core::review::MergeStrategy::SquashMerge);
    assert_eq!(state.merge.confirm_label(), "Confirm Squash");
    state.set_merge_commit_message("   ");
    assert_eq!(state.merge.trimmed_commit_message(), None);
    state.set_merge_commit_message("feat(review): land worker PR");
    state.toggle_merge_auto_clean();
    assert!(state.merge.auto_clean);

    let req = state.begin_merge(false).expect("begin merge");
    assert_eq!(req.worker_id, "wrk-1");
    assert_eq!(req.strategy, mt_core::review::MergeStrategy::SquashMerge);
    assert!(req.auto_clean);
    assert!(!req.allow_branch_mismatch);
    assert_eq!(req.commit_message.as_deref(), Some("feat(review): land worker PR"));
    assert!(state.merge.busy);
    assert!(state.begin_merge(false).is_none());

    // BranchMismatch outcome clears busy and supports retrying with allow_branch_mismatch=true.
    state.apply_merge_outcome(mt_core::review::MergeOutcome::BranchMismatch {
        expected: "main".into(),
        actual: "feature".into(),
        message: "Main repository is on branch 'feature', expected 'main'.".into(),
    });
    assert!(!state.merge.busy);
    let retry_req = state.begin_merge(true).expect("retry allowing mismatch");
    assert!(retry_req.allow_branch_mismatch);

    // Conflicts outcome records files cleanly without marking merged.
    state.apply_merge_outcome(mt_core::review::MergeOutcome::Conflicts {
        files: vec!["src/main.rs".into()],
        message: "Squash merge conflicted on 1 file(s) and was aborted.".into(),
    });
    assert!(!state.snapshot.as_ref().expect("snap").merged);

    // Hard error surfaces message and clears busy.
    assert!(state.begin_merge(false).is_some());
    state.apply_merge_error("worker wrk-1 is still active");
    assert!(!state.merge.busy);
    assert!(state
        .merge
        .error
        .as_deref()
        .is_some_and(|e| e.contains("still active")));

    // Successful merge without auto-clean enables post-merge Clean up worktree flow.
    state.toggle_merge_auto_clean(); // false
    assert!(state.begin_merge(false).is_some());
    state.apply_merge_outcome(mt_core::review::MergeOutcome::Merged {
        strategy: mt_core::review::MergeStrategy::SquashMerge,
        commit: "abcdef1234567890".into(),
        commit_count: 1,
        auto_committed: true,
        cleaned: false,
        message: "Squash-merged mt/wrk-1 into main.".into(),
        warning: None,
    });
    assert!(state.snapshot.as_ref().expect("snap").merged);
    assert!(!state.snapshot.as_ref().expect("snap").cleaned);
    assert_eq!(super::short_commit_sha("abcdef1234567890"), "abcdef12");
    // P1-2: Once merged, Confirm is disabled and begin_merge() refuses re-merging.
    assert_eq!(state.merge.confirm_label_for(true), "Merged");
    assert_eq!(state.merge.confirm_label_for(false), "Confirm Squash");
    assert!(state.begin_merge(false).is_none());
    assert_eq!(
        state.merge.error.as_deref(),
        Some("This worktree has already been merged.")
    );

    let clean_wid = state.begin_clean_worktree().expect("begin clean");
    assert_eq!(clean_wid, "wrk-1");
    assert!(state.merge.clean_busy);
    state.apply_clean_success();
    assert!(!state.merge.clean_busy);
    assert!(state.snapshot.as_ref().expect("snap").cleaned);
    assert!(!state.can_open_merge_panel());
    assert!(state.merge.clean_notice.is_some());

    // Esc dismissal closes comment editor first, then merge panel.
    state.open_merge_panel();
    state.open_comment_for_line(0, 0, 2, false);
    assert!(state.dismiss_inline_panel());
    assert!(state.editor.is_none());
    assert!(state.merge.open);
    assert!(state.dismiss_inline_panel());
    assert!(!state.merge.open);
    assert!(!state.dismiss_inline_panel());
}

#[test]
fn summary_and_worker_overlay_open_worker_merge_entry() {
    let mut ui = OrchestrationUi::default();
    ui.apply_workers_snapshot(vec![
        worker_record("wrk-live", Some(live_worktree(false))),
        worker_record("wrk-cleaned", Some(live_worktree(true))),
    ]);

    ui.request_open_summary("sess-parent");
    assert_eq!(
        ui.perform_action(&OrchestrationUiAction::OpenWorkerMerge {
            worker_id: "wrk-live".into()
        }),
        vec![OrchestrationUiAction::OpenWorkerMerge {
            worker_id: "wrk-live".into()
        }]
    );
    assert_eq!(ui.active_worker_id(), Some("wrk-live"));
    assert_eq!(ui.worker_overlay_mode(), WorkerOverlayMode::Review);
    assert_eq!(ui.summary_session_id(), Some("sess-parent"));

    // Cleaned worktree cannot open merge overlay.
    assert!(ui.request_open_worker_merge("wrk-cleaned").is_none());
}

fn workspace_target(cwd: &str, session_id: &str) -> ReviewTarget {
    ReviewTarget::Workspace {
        cwd: cwd.to_string(),
        session_id: session_id.to_string(),
    }
}

fn sample_workspace_snapshot(
    cwd: &str,
    session_id: &str,
    files: Vec<ReviewFile>,
) -> ReviewSnapshot {
    let mut snap = sample_snapshot(files, Vec::new(), true);
    snap.target = workspace_target(cwd, session_id);
    snap.repo_root = cwd.to_string();
    snap.work_dir = cwd.to_string();
    snap.branch = Some("main".to_string());
    snap.base_branch = Some("main".to_string());
    snap.base_ref = "HEAD".to_string();
    snap
}

#[test]
fn workspace_review_hides_merge_and_routes_feedback_to_active_chat() {
    let target = workspace_target("C:\\projects\\demo", "chat-tab-42");
    let mut state = ReviewViewState::new(target.clone());
    state.apply_snapshot(sample_workspace_snapshot(
        "C:\\projects\\demo",
        "chat-tab-42",
        vec![sample_text_file("src/lib.rs", false)],
    ));

    // Workspace mode hides all worktree-only Merge / Clean / Conflict actions.
    assert!(state.is_workspace_target());
    assert_eq!(state.target_worker_id(), None);
    assert_eq!(state.target_workspace_session_id(), Some("chat-tab-42"));
    assert!(!state.can_open_merge_panel());
    assert!(!state.toggle_merge_panel());
    state.open_merge_panel();
    assert!(!state.merge.open);
    assert!(state.begin_merge(false).is_none());
    assert!(state.begin_clean_worktree().is_none());
    assert!(!state.begin_sending_conflict_feedback());

    // Inline commenting and Send feedback (N) remain fully functional.
    assert!(!state.can_send_feedback());
    state.open_comment_for_line(0, 0, 2, false);
    state.set_editor_body("Handle empty input cleanly here.");
    state.save_comment_draft().expect("save workspace comment");
    assert_eq!(state.comment_count(), 1);
    assert!(state.can_send_feedback());

    // Same target keeps unsent comment drafts intact when refreshing or reopening.
    assert!(!state.set_target(target.clone()));
    assert_eq!(state.comment_count(), 1);

    // Send failure preserves drafted comments and reports chat-scoped error copy.
    let (send_target, comments) = state
        .begin_sending_feedback()
        .expect("begin workspace feedback");
    assert_eq!(send_target, target);
    assert_eq!(comments.len(), 1);
    let formatted = mt_core::review::format_review_feedback(&send_target, &comments, None);
    assert!(formatted.contains("C:\\projects\\demo"));
    assert!(formatted.contains("src/lib.rs:L2"));
    assert!(!formatted.contains("L2-L2"));
    assert!(formatted.contains("Handle empty input cleanly here."));

    state.apply_feedback_error("Active chat session is no longer open.");
    assert!(!state.sending_feedback);
    assert_eq!(state.comment_count(), 1);
    let err_banner = state.feedback_banner.as_ref().expect("error banner");
    assert!(err_banner.message.contains("Failed to send feedback to chat:"));
    assert!(err_banner.worker_id_for_chat.is_none());

    // Successful delivery to active chat clears comments and leaves no worker chat button.
    let _ = state
        .begin_sending_feedback()
        .expect("retry workspace feedback");
    state.apply_feedback_sent(1, true, Some("active chat"));
    assert!(!state.sending_feedback);
    assert_eq!(state.comment_count(), 0);
    let ok_banner = state.feedback_banner.as_ref().expect("success banner");
    assert_eq!(ok_banner.message, "Sent 1 review comment to active chat.");
    assert!(ok_banner.worker_id_for_chat.is_none());

    // A workspace target without an active session id cannot dispatch feedback.
    let mut headless_ws = ReviewViewState::new(workspace_target("C:\\projects\\demo", "  "));
    headless_ws.apply_snapshot(sample_workspace_snapshot(
        "C:\\projects\\demo",
        "  ",
        vec![sample_text_file("src/lib.rs", false)],
    ));
    headless_ws.open_comment_for_line(0, 0, 2, false);
    headless_ws.set_editor_body("note");
    headless_ws.save_comment_draft().expect("save note");
    assert!(!headless_ws.can_send_feedback());
}

#[test]
fn workspace_review_non_git_directory_degrades_to_read_only_state() {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "mt-review-non-git-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let cwd = dir.to_string_lossy().to_string();
    let target = workspace_target(&cwd, "chat-non-git");

    let err = mt_core::review::load_review_snapshot(&target)
        .expect_err("non-git temp dir should report non-git error");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(is_not_git_repository_error(&err));
    assert!(!is_not_git_repository_error("permission denied"));

    let mut state = ReviewViewState::new(target);
    state.begin_loading();
    state.apply_error(err);
    assert!(!state.loading);
    assert!(state.snapshot.is_none());
    assert!(state.is_not_git_repo());
    assert!(!state.can_open_merge_panel());
    assert!(!state.can_send_feedback());
}

#[test]
fn inline_comment_draft_is_preserved_on_accidental_click() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    state.apply_snapshot(sample_snapshot(
        vec![sample_text_file("src/a.rs", false)],
        vec![],
        true,
    ));

    // Open comment on new-side L1 (line_idx=0) and type a non-empty draft.
    assert_eq!(state.open_comment_for_line(0, 0, 0, false), Some(String::new()));
    state.set_editor_body("Important architectural note");

    // Non-shift click on another new-side line (L2, line_idx=2) extends range and keeps draft.
    let kept = state.open_comment_for_line(0, 0, 2, false);
    assert_eq!(kept.as_deref(), Some("Important architectural note"));
    let ed = state.editor.as_ref().expect("editor preserved");
    assert_eq!(ed.anchor.normalized_range(), (1, 2));
    assert_eq!(ed.body, "Important architectural note");
    assert!(ed.error.is_none());

    // Clicking a deletion line (Old side, line_idx=1) while draft is non-empty keeps draft + warns.
    let kept_diff_side = state.open_comment_for_line(0, 0, 1, false);
    assert_eq!(kept_diff_side.as_deref(), Some("Important architectural note"));
    let ed2 = state.editor.as_ref().expect("editor still preserved");
    assert_eq!(ed2.anchor.side, mt_core::review::LineSide::New);
    assert!(ed2.error.is_some());
}

#[test]
fn keyboard_navigation_moves_lines_jumps_hunks_and_switches_files() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    let mut f1 = sample_text_file("src/a.rs", false);
    f1.hunks.push(ReviewHunk {
        header: "@@ -10,1 +10,2 @@".to_string(),
        old_start: 10,
        old_count: 1,
        new_start: 10,
        new_count: 2,
        lines: vec![
            sample_line(DiffLineKind::Context, Some(10), Some(10), "fn second() {"),
            sample_line(DiffLineKind::Add, None, Some(11), "    ok();"),
        ],
    });
    let f2 = sample_text_file("src/b.rs", false);
    state.apply_snapshot(sample_snapshot(vec![f1, f2], vec![], true));

    // j moves focus to first commentable diff line, then next line.
    let r1 = state.move_focused_line(1).expect("first line");
    let r2 = state.move_focused_line(1).expect("second line");
    assert!(r2 > r1);
    assert_eq!(state.move_focused_line(-1), Some(r1));

    // n jumps to second hunk in f1.
    let hunk2_row = state.step_hunk_or_file(1).expect("jump to hunk 2");
    assert!(hunk2_row > r2);
    assert_eq!(state.selected_file, 0);

    // Next n advances to file 2 because no more hunks remain in f1.
    let f2_row = state.step_hunk_or_file(1).expect("advance to file 2");
    assert_eq!(state.selected_file, 1);
    assert_eq!(state.focused_row, Some(f2_row));

    // Enter opens inline comment editor at focused line.
    assert_eq!(state.open_comment_at_focused_line(), Some(String::new()));
    assert!(state.editor.is_some());

    // p from first hunk of file 2 steps back to file 1.
    state.cancel_comment_editor();
    let back_row = state.step_hunk_or_file(-1).expect("step back to file 1");
    assert_eq!(state.selected_file, 0);
    assert_eq!(state.focused_row, Some(back_row));
}

#[test]
fn polish_helpers_wrap_tooltips_resume_confirm_merge_unavail_freshness_and_refresh_reset() {
    // P1-3: Wrap toggle persists across target switches.
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    assert!(!state.wrap_lines);
    assert!(state.toggle_wrap_lines());
    assert!(state.wrap_lines);

    // P2-1: Middle ellipsis preserves filename.
    assert_eq!(middle_ellipsis_path("src/lib.rs", 24), "src/lib.rs");
    let short = middle_ellipsis_path("crates/mt-gpui-app/src/review/rows.rs", 20);
    assert!(short.ends_with("rows.rs"), "filename must stay visible: {short}");
    assert!(short.contains('…'), "expected ellipsis: {short}");
    assert!(short.chars().count() <= 20);

    // P1-5: format_file_list_with_more shows (+N more) when total exceeds displayed items.
    let five: Vec<String> = (1..=5).map(|i| format!("f{i}.rs")).collect();
    assert_eq!(
        super::format_file_list_with_more(&five, 7),
        "f1.rs, f2.rs, f3.rs, f4.rs, f5.rs (+2 more)"
    );
    assert_eq!(
        super::format_file_list_with_more(&five, 5),
        "f1.rs, f2.rs, f3.rs, f4.rs, f5.rs"
    );

    // P2-4: Snapshot failure + Merge click surfaces explicit error instead of no-op.
    state.begin_loading();
    state.open_merge_panel();
    state.apply_error("worktree directory no longer exists");
    assert!(state.show_merge_button());
    assert!(state.merge.open);
    assert_eq!(
        state.merge.error.as_deref(),
        Some("Review snapshot is unavailable; refresh first.")
    );
    state.close_merge_panel();
    assert!(state.toggle_merge_panel());
    assert_eq!(
        state.merge.error.as_deref(),
        Some("Review snapshot is unavailable; refresh first.")
    );

    // P2-5 + P2-6: apply_snapshot_at records timestamp, clears stale & old merge outcome/error,
    // while preserving user's strategy, auto_clean, and commit message.
    state.set_merge_strategy(mt_core::review::MergeStrategy::CherryPick);
    state.toggle_merge_auto_clean();
    state.set_merge_commit_message("custom msg");
    state.merge.outcome = Some(mt_core::review::MergeOutcome::NothingToMerge {
        message: "old".into(),
    });
    state.merge.clean_notice = Some("old notice".into());

    let snap = sample_snapshot(vec![sample_text_file("src/a.rs", false)], vec![], true);
    state.apply_snapshot_at(snap.clone(), 1_700_000_000);
    assert_eq!(state.snapshot_loaded_at_secs, Some(1_700_000_000));
    assert_eq!(
        state.snapshot_loaded_label.as_deref(),
        Some(format_snapshot_time_utc(1_700_000_000).as_str())
    );
    assert!(!state.snapshot_stale);
    assert!(state.merge.outcome.is_none());
    assert!(state.merge.error.is_none());
    assert!(state.merge.clean_notice.is_none());
    assert_eq!(state.merge.strategy, mt_core::review::MergeStrategy::CherryPick);
    assert!(state.merge.auto_clean);
    assert_eq!(state.merge.commit_message, "custom msg");

    // Freshness check: fresh within 15s, refreshes when >= 15s or marked stale.
    assert!(!state.needs_refresh_on_open(&worker_target("wrk-1"), 1_700_000_010, 15));
    assert!(state.needs_refresh_on_open(&worker_target("wrk-1"), 1_700_000_020, 15));
    assert!(state.mark_snapshot_stale());
    assert!(state.needs_refresh_on_open(&worker_target("wrk-1"), 1_700_000_001, 15));

    // P2-2: Send feedback tooltip explains disabled states.
    assert_eq!(
        state.send_feedback_tooltip(),
        Some("Add at least one inline comment first")
    );
    state.open_comment_for_line(0, 0, 2, false);
    state.set_editor_body("Fix edge case");
    state.save_comment_draft().expect("save comment");
    assert_eq!(state.send_feedback_tooltip(), None);

    // P2-3: Finished/inactive worker triggers lightweight resume confirmation first.
    state.set_worker_is_active(Some(false));
    assert_eq!(
        state.request_send_feedback_or_confirm(false),
        FeedbackSendDecision::NeedsResumeConfirm
    );
    assert!(state.pending_resume_feedback);
    assert!(!state.sending_feedback);

    // Esc dismisses resume confirmation cleanly.
    assert!(state.dismiss_inline_panel());
    assert!(!state.pending_resume_feedback);

    // Confirming dispatches and sets Sending… tooltip.
    assert!(matches!(
        state.request_send_feedback_or_confirm(true),
        FeedbackSendDecision::Dispatch(_, _)
    ));
    assert!(state.sending_feedback);
    assert_eq!(state.send_feedback_tooltip(), Some("Sending…"));
}

#[test]
fn step_hunk_without_focus_n_uses_first_hunk_and_p_uses_last_hunk() {
    // Multi-hunk single file, focused_row = None.
    let mut f1 = sample_text_file("src/a.rs", false);
    f1.hunks.push(ReviewHunk {
        header: "@@ -20,1 +20,2 @@".to_string(),
        old_start: 20,
        old_count: 1,
        new_start: 20,
        new_count: 2,
        lines: vec![
            sample_line(DiffLineKind::Context, Some(20), Some(20), "fn second() {"),
            sample_line(DiffLineKind::Add, None, Some(21), "    ok();"),
        ],
    });
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    state.apply_snapshot(sample_snapshot(vec![f1], vec![], true));
    state.focused_row = None;

    let first_hunk_target = state
        .rows
        .iter()
        .position(|r| matches!(r, FlatReviewRow::DiffLine { file_idx: 0, hunk_idx: 0, line_idx: 0 }))
        .expect("first hunk diff row");
    let second_hunk_target = state
        .rows
        .iter()
        .position(|r| matches!(r, FlatReviewRow::DiffLine { file_idx: 0, hunk_idx: 1, line_idx: 0 }))
        .expect("second hunk diff row");

    // n with no focus goes to the FIRST hunk (not the second).
    assert_eq!(state.step_hunk_or_file(1), Some(first_hunk_target));
    assert_eq!(state.focused_row, Some(first_hunk_target));
    assert_eq!(state.selected_file, 0);

    // p with no focus goes to the LAST hunk of current file, without changing file.
    state.focused_row = None;
    assert_eq!(state.step_hunk_or_file(-1), Some(second_hunk_target));
    assert_eq!(state.focused_row, Some(second_hunk_target));
    assert_eq!(state.selected_file, 0);

    // Single-hunk file: n with focused_row = None lands on hunk 1 itself, and a second n
    // on a 1-file snapshot stays put (no jump to next file / None surprise on first press).
    let single_file = sample_text_file("src/single.rs", false);
    let mut single_state = ReviewViewState::new(worker_target("wrk-1"));
    single_state.apply_snapshot(sample_snapshot(vec![single_file], vec![], true));
    single_state.focused_row = None;
    let single_target = single_state
        .rows
        .iter()
        .position(|r| matches!(r, FlatReviewRow::DiffLine { file_idx: 0, hunk_idx: 0, line_idx: 0 }))
        .expect("single hunk diff row");
    assert_eq!(single_state.step_hunk_or_file(1), Some(single_target));
    assert_eq!(single_state.focused_row, Some(single_target));

    // p with focused_row = None and current file having no hunks (binary) falls back to
    // the previous file's hunk row.
    let f_text = sample_text_file("src/text.rs", false);
    let f_bin = sample_binary_file("assets/logo.png");
    let mut mixed_state = ReviewViewState::new(worker_target("wrk-1"));
    mixed_state.apply_snapshot(sample_snapshot(vec![f_text, f_bin], vec![], true));
    assert!(mixed_state.select_file(1));
    mixed_state.focused_row = None;
    let fallback = mixed_state.step_hunk_or_file(-1).expect("fallback to previous file");
    assert_eq!(mixed_state.selected_file, 0);
    assert_eq!(mixed_state.focused_row, Some(fallback));
    assert!(matches!(mixed_state.rows[fallback], FlatReviewRow::DiffLine { .. }));
}

#[test]
fn worktree_clean_defaults_to_non_force_and_confirms_force_explicitly() {
    let mut state = ReviewViewState::new(worker_target("wrk-1"));
    let mut snap = sample_snapshot(vec![sample_text_file("src/a.rs", false)], vec![], false);
    snap.merged = true;
    state.apply_snapshot(snap);

    // Even when snapshot.merged == true, default cleanup attempt is non-forced.
    let worker_id = state.begin_clean_worktree().expect("begin clean");
    assert_eq!(worker_id, "wrk-1");
    assert!(state.merge.clean_busy);

    // Backend refuses with dirty/unmerged marker -> confirmation bar state, not error banner.
    let reason = format!(
        "{}: worktree has uncommitted changes",
        mt_core::review::WORKTREE_CLEAN_UNSAFE_ERR_MARKER
    );
    state.require_clean_force_confirmation(&reason);
    assert!(!state.merge.clean_busy);
    assert!(state.merge.clean_force_confirm.is_some());
    assert!(state.merge.error.is_none());

    // Cancel clears confirmation; confirming dispatches force=true flow and clears bar.
    assert!(state.cancel_clean_force_confirmation());
    assert!(state.merge.clean_force_confirm.is_none());
    assert!(!state.cancel_clean_force_confirmation());

    state.require_clean_force_confirmation(&reason);
    assert_eq!(state.confirm_force_clean_worktree(), Some("wrk-1".to_string()));
    assert!(state.merge.clean_busy);
    assert!(state.merge.clean_force_confirm.is_none());
    assert_eq!(state.confirm_force_clean_worktree(), None, "cannot double-confirm while busy");
    state.apply_clean_success();
    assert!(state.snapshot.as_ref().unwrap().cleaned);

    // Active worker blocks both initial clean and force confirm with a clear stop-worker hint.
    let mut active_state = ReviewViewState::new(worker_target("wrk-1"));
    active_state.apply_snapshot(sample_snapshot(vec![sample_text_file("src/a.rs", false)], vec![], false));
    active_state.set_worker_is_active(Some(true));
    assert_eq!(active_state.begin_clean_worktree_with_force(false), None);
    assert!(active_state.merge.error.as_deref().unwrap_or("").contains("stop the worker"));

    active_state.set_worker_is_active(Some(false));
    assert_eq!(active_state.begin_clean_worktree_with_force(false), Some("wrk-1".to_string()));
    active_state.require_clean_force_confirmation(&reason);
    active_state.set_worker_is_active(Some(true));
    assert_eq!(active_state.confirm_force_clean_worktree(), None);
    assert!(active_state.merge.error.as_deref().unwrap_or("").contains("stop the worker"));
    assert!(active_state.merge.clean_force_confirm.is_none());
}
