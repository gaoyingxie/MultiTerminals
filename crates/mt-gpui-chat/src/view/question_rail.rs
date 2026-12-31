//! Pure question-rail model for the GPUI chat transcript.

use std::ops::Range;

use crate::model::find::visible_row;
use crate::view::state::{DisplayRow, Role, TimelineItem};

pub const RAIL_MIN_QUESTIONS: usize = 4;
pub const RAIL_MAX_MARKS: usize = 40;
pub const RAIL_MARK_STEP_PX: f32 = 16.0;
pub const RAIL_DEFAULT_HEIGHT_PX: f32 = 480.0;
pub const RAIL_LATCH_TOLERANCE_PX: f32 = 2.0;
const RAIL_PREVIEW_CHARS: usize = 220;
const RAIL_LABEL_CHARS: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionRow { pub row_index: usize, pub text: String }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RailMark { pub row_index: usize, pub preview: String, pub label: String }

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RailModel { pub visible: bool, pub fit: usize, pub step: usize, pub marks: Vec<RailMark>, pub signature: String }

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RailJumpLatch { pub row: usize, pub landed_rel_top_px: Option<f32> }

impl RailJumpLatch {
    pub fn pending(row: usize) -> Self { Self { row, landed_rel_top_px: None } }
    pub fn land(&mut self, rel_top_px: f32) { self.landed_rel_top_px = Some(rel_top_px); }
    pub fn is_still_locked(self, cur_rel_top_px: Option<f32>) -> bool {
        self.landed_rel_top_px.map_or(true, |landed| cur_rel_top_px.is_some_and(|cur| (cur - landed).abs() <= RAIL_LATCH_TOLERANCE_PX))
    }
}

fn prompt_text(item: &TimelineItem) -> String {
    visible_row("user", &item.text).text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn collect_questions(timeline: &[TimelineItem]) -> Vec<QuestionRow> {
    timeline.iter().enumerate().filter(|(_, i)| i.role == Role::User)
        .map(|(row_index, i)| QuestionRow { row_index, text: prompt_text(i) }).collect()
}

pub fn collect_display_questions(timeline: &[TimelineItem], display: &[DisplayRow]) -> Vec<QuestionRow> {
    display.iter().enumerate().filter_map(|(row_index, row)| match row {
        DisplayRow::Item { item_index } => timeline.get(*item_index).filter(|i| i.role == Role::User).map(|i| QuestionRow { row_index, text: prompt_text(i) }),
        _ => None,
    }).collect()
}

fn take_chars(text: &str, limit: usize) -> String { text.chars().take(limit).collect() }

pub fn rail_fit(height_px: f32) -> usize {
    let height = if height_px.is_finite() && height_px > 0.0 { height_px } else { RAIL_DEFAULT_HEIGHT_PX };
    (((height + 2.0) / RAIL_MARK_STEP_PX).floor() as isize).max(1) as usize
}

pub fn rail_model(questions: &[QuestionRow], height_px: f32) -> RailModel {
    rail_model_with_protected(questions, height_px, &[])
}

pub fn rail_model_with_protected(questions: &[QuestionRow], height_px: f32, protected_rows: &[usize]) -> RailModel {
    let (fit, n) = (rail_fit(height_px), questions.len());
    if n < RAIL_MIN_QUESTIONS {
        let joined = questions.iter().map(|q| q.row_index.to_string()).collect::<Vec<_>>().join("|");
        return RailModel { visible: false, fit, step: 1, marks: Vec::new(), signature: format!("{fit}|{joined}") };
    }
    let cap = fit.clamp(1, RAIL_MAX_MARKS);
    let step = n.div_ceil(cap).max(1);
    let mut indices: Vec<usize> = if n <= cap { (0..n).collect() }
        else if cap == 1 { vec![n - 1] }
        else { (0..cap).map(|k| (k * (n - 1) + (cap - 1) / 2) / (cap - 1)).collect() };
    if n > cap && cap > 1 {
        let mut protected = vec![0, n - 1];
        for &row_ix in protected_rows {
            if let Some(qi) = questions.iter().position(|q| q.row_index == row_ix) {
                if !protected.contains(&qi) { protected.push(qi); }
            }
        }
        for &p in &protected {
            if indices.contains(&p) { continue; }
            if let Some((pos, _)) = indices.iter().enumerate().filter(|(_, idx)| !protected.contains(idx)).min_by_key(|(_, idx)| idx.abs_diff(p)) {
                indices[pos] = p;
            }
        }
        indices.sort_unstable();
    }
    let marks: Vec<RailMark> = indices.into_iter().map(|i| {
        let q = &questions[i];
        RailMark {
            row_index: q.row_index,
            preview: if q.text.is_empty() { "(empty message)".into() } else { take_chars(&q.text, RAIL_PREVIEW_CHARS) },
            label: if q.text.is_empty() { "Jump to this question".into() } else { take_chars(&q.text, RAIL_LABEL_CHARS) },
        }
    }).collect();
    let joined = marks.iter().map(|m| m.row_index.to_string()).collect::<Vec<_>>().join("|");
    RailModel { visible: true, fit, step, marks, signature: format!("{fit}|{joined}") }
}

fn reading_row(visible_range: &Range<usize>) -> usize {
    if visible_range.is_empty() {
        visible_range.start
    } else {
        visible_range.start + (visible_range.end - 1 - visible_range.start) / 2
    }
}

pub fn active_question_for_row(questions: &[QuestionRow], reading_row: usize, highlight_last: bool) -> Option<usize> {
    let first = questions.first()?;
    if highlight_last { return questions.last().map(|q| q.row_index); }
    Some(questions.iter().take_while(|q| q.row_index <= reading_row).last().unwrap_or(first).row_index)
}
pub fn active_mark_for_row(marks: &[RailMark], reading_row: usize, pinned: bool) -> Option<usize> {
    let first = marks.first()?;
    if pinned { return marks.last().map(|m| m.row_index); }
    Some(marks.iter().take_while(|m| m.row_index <= reading_row).last().unwrap_or(first).row_index)
}

pub fn active_mark(marks: &[RailMark], visible_range: &Range<usize>, pinned: bool) -> Option<usize> {
    active_mark_for_row(marks, reading_row(visible_range), pinned)
}

pub fn next_question(marks: &[RailMark], active_row: usize) -> Option<usize> {
    marks.iter().find(|m| m.row_index > active_row).map(|m| m.row_index)
}

/// Height-independent next-question target for the status bar's
/// "Jump to this question" button, computed directly from cached question rows.
pub fn next_question_after_row(questions: &[QuestionRow], reading_row: usize) -> Option<usize> {
    if questions.len() < RAIL_MIN_QUESTIONS { return None; }
    let active = questions.iter().take_while(|q| q.row_index <= reading_row).last().unwrap_or(&questions[0]);
    questions.iter().find(|q| q.row_index > active.row_index).map(|q| q.row_index)
}

pub fn next_question_after_reading(questions: &[QuestionRow], visible_range: &Range<usize>) -> Option<usize> {
    next_question_after_row(questions, reading_row(visible_range))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::state::{ChatMessage, build_timeline};

    fn timeline(user_prompts: &[&str]) -> Vec<TimelineItem> {
        let mut messages = Vec::new();
        for prompt in user_prompts {
            messages.push(ChatMessage::new(Role::User, *prompt));
            messages.push(ChatMessage::new(Role::Assistant, "reply"));
        }
        build_timeline(&messages)
    }

    #[test]
    fn collects_only_user_rows_with_collapsed_text() {
        let rows = collect_questions(&timeline(&["  first\n  question ", "second"]));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].row_index, 0);
        assert_eq!(rows[0].text, "first question");
        assert_eq!(rows[1].row_index, 2);
        assert_eq!(rows[1].text, "second");
    }

    #[test]
    fn rail_hides_below_four_prompts() {
        let rows = collect_questions(&timeline(&["one", "two", "three"]));
        let model = rail_model(&rows, 480.0);
        assert!(!model.visible);
        assert!(model.marks.is_empty());

        let rows = collect_questions(&timeline(&["one", "two", "three", "four"]));
        let model = rail_model(&rows, 480.0);
        assert!(model.visible);
        assert_eq!(model.marks.len(), 4);
    }

    #[test]
    fn rail_samples_to_fit_height_and_always_keeps_last() {
        let prompts: Vec<String> = (0..10).map(|index| format!("prompt {index}")).collect();
        let refs: Vec<&str> = prompts.iter().map(String::as_str).collect();
        let rows = collect_questions(&timeline(&refs));
        // 60px fits floor(62 / 16) = 3 marks -> step = ceil(10 / 3) = 4.
        let model = rail_model(&rows, 60.0);
        assert_eq!(model.fit, 3);
        assert_eq!(model.step, 4);
        let marked: Vec<usize> = model.marks.iter().map(|mark| mark.row_index).collect();
        // rows are 0, 2, 4, ...; uniform sample of 3 over 0..10 picks indices 0, 5, 9 -> rows 0, 10, 18.
        assert_eq!(marked, vec![0, 10, 18]);

        let taller = rail_model(&rows, 480.0);
        assert_ne!(model.signature, taller.signature);
        assert_eq!(taller.marks.len(), 10);
    }

    #[test]
    fn rail_caps_at_forty_marks() {
        let prompts: Vec<String> = (0..200).map(|index| format!("q{index}")).collect();
        let refs: Vec<&str> = prompts.iter().map(String::as_str).collect();
        let rows = collect_questions(&timeline(&refs));
        let model = rail_model(&rows, 2000.0);
        // Uniform sampling caps strictly at RAIL_MAX_MARKS (no MAX+1 tail cluster).
        assert_eq!(model.marks.len(), RAIL_MAX_MARKS);
        assert_eq!(model.marks.last().unwrap().row_index, rows.last().unwrap().row_index);
    }

    #[test]
    fn active_mark_follows_reading_position_and_pin() {
        let marks = vec![
            RailMark { row_index: 0, preview: "a".into(), label: "a".into() },
            RailMark { row_index: 10, preview: "b".into(), label: "b".into() },
            RailMark { row_index: 20, preview: "c".into(), label: "c".into() },
        ];
        assert_eq!(active_mark(&marks, &(0..5), false), Some(0));
        assert_eq!(active_mark(&marks, &(6..15), false), Some(10));
        assert_eq!(active_mark(&marks, &(16..30), false), Some(20));
        assert_eq!(active_mark(&marks, &(0..5), true), Some(20));
        assert_eq!(active_mark(&[], &(0..5), true), None);
    }

    #[test]
    fn next_question_is_the_following_mark() {
        let marks = vec![
            RailMark { row_index: 0, preview: "a".into(), label: "a".into() },
            RailMark { row_index: 10, preview: "b".into(), label: "b".into() },
        ];
        assert_eq!(next_question(&marks, 0), Some(10));
        assert_eq!(next_question(&marks, 10), None);
    }

    #[test]
    fn next_question_after_reading_is_height_independent() {
        let rows = collect_questions(&timeline(&["one", "two", "three", "four"]));
        let short = collect_questions(&timeline(&["one", "two", "three"]));
        assert_eq!(next_question_after_reading(&short, &(0..2)), None);
        assert_eq!(next_question_after_reading(&rows, &(0..2)), Some(2));
        assert_eq!(next_question_after_reading(&rows, &(2..4)), Some(4));
        assert_eq!(next_question_after_reading(&rows, &(6..10)), None);
    }

    #[test]
    fn display_questions_map_to_display_row_indices() {
        let items = timeline(&["first", "second", "third", "fourth"]);
        let display: Vec<DisplayRow> = items
            .iter()
            .enumerate()
            .flat_map(|(item_index, item)| {
                if item.role == Role::User {
                    // Simulate a tool-run row inserted between prompts.
                    vec![
                        DisplayRow::Item { item_index },
                        DisplayRow::ToolRun {
                            id: "run".into(),
                            item_indices: Vec::new(),
                        },
                    ]
                } else {
                    vec![DisplayRow::Item { item_index }]
                }
            })
            .collect();
        let rows = collect_display_questions(&items, &display);
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].row_index, 0);
        assert_eq!(rows[1].row_index, 3);
        assert_eq!(rows[2].row_index, 6);
        assert_eq!(rows[3].row_index, 9);
    }

    #[test]
    fn rail_jump_latch_holds_within_two_pixels_and_unlocks_beyond() {
        let mut latch = RailJumpLatch::pending(18);
        assert!(latch.is_still_locked(None), "pending latch holds until jump lands");
        latch.land(340.0);
        assert!(latch.is_still_locked(Some(340.0)));
        assert!(latch.is_still_locked(Some(342.0)));
        assert!(latch.is_still_locked(Some(338.0)));
        assert!(!latch.is_still_locked(Some(342.1)));
        assert!(!latch.is_still_locked(Some(337.9)));
        assert!(!latch.is_still_locked(None));
    }

    #[test]
    fn rail_uniform_sampling_protects_active_hover_jump_first_last_without_exceeding_cap() {
        let prompts: Vec<String> = (0..100).map(|i| format!("q{i}")).collect();
        let refs: Vec<&str> = prompts.iter().map(String::as_str).collect();
        let rows = collect_questions(&timeline(&refs));

        // Unprotected uniform sample of 100 prompts capped at 40 has no MAX+1 tail cluster.
        let base = rail_model(&rows, 2000.0);
        assert_eq!(base.marks.len(), RAIL_MAX_MARKS);
        let gaps: Vec<usize> = base.marks.windows(2).map(|w| w[1].row_index - w[0].row_index).collect();
        assert!(*gaps.iter().max().unwrap() - *gaps.iter().min().unwrap() <= 2, "uniform gaps expected: {gaps:?}");

        // Pick 3 non-sampled interior question rows as active / hover / jump_target.
        let unsampled: Vec<usize> = rows.iter().map(|q| q.row_index)
            .filter(|r| !base.marks.iter().any(|m| m.row_index == *r))
            .take(3).collect();
        assert_eq!(unsampled.len(), 3);
        let protected = rail_model_with_protected(&rows, 2000.0, &unsampled);
        assert_eq!(protected.marks.len(), RAIL_MAX_MARKS, "eviction must keep exact cap");
        assert_eq!(protected.marks.first().unwrap().row_index, rows.first().unwrap().row_index);
        assert_eq!(protected.marks.last().unwrap().row_index, rows.last().unwrap().row_index);
        for &r in &unsampled {
            assert!(protected.marks.iter().any(|m| m.row_index == r), "protected row {r} must be drawn");
        }
        assert!(protected.marks.windows(2).all(|w| w[0].row_index < w[1].row_index), "marks must stay strictly sorted");
        assert_eq!(active_mark_for_row(&protected.marks, unsampled[0], false), Some(unsampled[0]));
    }

}
