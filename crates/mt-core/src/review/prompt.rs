//! Prompt formatters for inline review feedback and merge conflict follow-ups.

use super::{LineSide, ReviewComment, ReviewTarget};

/// Format grouped inline review comments and an optional general note into a
/// structured Markdown prompt ready to send to a worker or chat session.
pub fn format_review_prompt(
    target: &ReviewTarget,
    comments: &[ReviewComment],
    general_note: Option<&str>,
) -> String {
    let mut out = String::new();
    match target {
        ReviewTarget::Worker { worker_id } => {
            out.push_str(&format!(
                "Code review feedback for worker `{worker_id}`. Please address the following items:\n"
            ));
        }
        ReviewTarget::Workspace { cwd, .. } => {
            out.push_str(&format!(
                "Code review feedback for workspace `{cwd}`. Please address the following items:\n"
            ));
        }
    }

    if let Some(note) = general_note.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("\n## General Note\n\n");
        out.push_str(note);
        out.push('\n');
    }

    // Group comments by file path while preserving first-seen file order.
    let mut group_order: Vec<&str> = Vec::new();
    for c in comments {
        if !group_order.contains(&c.path.as_str()) {
            group_order.push(c.path.as_str());
        }
    }

    for path in group_order {
        let mut group: Vec<&ReviewComment> = comments
            .iter()
            .filter(|c| c.path == path)
            .collect();
        group.sort_by_key(|c| (c.start_line, c.end_line));

        for comment in group {
            let (start, end) = if comment.start_line <= comment.end_line {
                (comment.start_line, comment.end_line)
            } else {
                (comment.end_line, comment.start_line)
            };
            let side_tag = match comment.side {
                LineSide::Old => " (old)",
                LineSide::New => "",
            };
            let range = if start == end {
                format!("L{start}")
            } else {
                format!("L{start}-L{end}")
            };
            out.push_str(&format!("\n### {path}:{range}{side_tag}\n"));

            let excerpt = comment.excerpt.trim_end_matches(['\r', '\n']);
            if !excerpt.is_empty() {
                let fence = safe_code_fence(excerpt);
                out.push_str(&fence);
                out.push('\n');
                out.push_str(excerpt);
                out.push('\n');
                out.push_str(&fence);
                out.push('\n');
            }

            let body = comment.body.trim();
            if !body.is_empty() {
                out.push('\n');
                out.push_str(body);
                out.push('\n');
            }
        }
    }

    out.trim_end().to_string()
}

/// Format a conflict resolution follow-up prompt to send back to a worker after
/// a merge attempt aborted on conflicts.
pub fn format_conflict_prompt(
    worker_id: &str,
    conflicts: &[String],
    target_branch: Option<&str>,
) -> String {
    let branch_desc = target_branch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|b| format!("branch `{b}`"))
        .unwrap_or_else(|| "the target branch".to_string());

    let mut out = format!(
        "Merging your worktree (`{worker_id}`) into {branch_desc} hit merge conflicts and was aborted to keep the main repository clean.\n"
    );

    if !conflicts.is_empty() {
        out.push_str("\nConflicting files:\n");
        for path in conflicts {
            out.push_str(&format!("- `{path}`\n"));
        }
    }

    out.push_str(&format!(
        "\nPlease merge or rebase onto {branch_desc} inside your worktree, resolve all conflicts cleanly without leaving conflict markers, re-run verification checks, and report `done` when ready to merge again."
    ));
    out
}

fn safe_code_fence(text: &str) -> String {
    let mut max_run = 0usize;
    let mut cur_run = 0usize;
    for ch in text.chars() {
        if ch == '`' {
            cur_run += 1;
            if cur_run > max_run {
                max_run = cur_run;
            }
        } else {
            cur_run = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}
