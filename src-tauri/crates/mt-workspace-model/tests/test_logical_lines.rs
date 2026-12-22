//! Tests for the pure parsing half of `src/renderer/file-links.ts`
//! (`logical_lines.rs`). The TS original has no standalone unit suite; these
//! assertions pin each pure step against the TS implementation's behavior.

use mt_workspace_model::logical_lines::*;

fn row(text: &str, is_wrapped: bool) -> BufferRow {
    BufferRow::from_text(text, is_wrapped)
}

#[derive(Debug, Clone, PartialEq)]
struct Cand {
    range: BufferRange,
    display_text: String,
}

impl LinkCandidate for Cand {
    fn range(&self) -> &BufferRange {
        &self.range
    }
    fn display_text(&self) -> &str {
        &self.display_text
    }
}

fn pos(x: usize, y: usize) -> BufferPos {
    BufferPos { x, y }
}

fn range(x1: usize, y1: usize, x2: usize, y2: usize) -> BufferRange {
    BufferRange {
        start: pos(x1, y1),
        end: pos(x2, y2),
    }
}

fn cand(x1: usize, y1: usize, x2: usize, y2: usize, text: &str) -> Cand {
    Cand {
        range: range(x1, y1, x2, y2),
        display_text: text.to_string(),
    }
}

// ------------------------------------------------------------ translate rows

#[test]
fn translate_ascii_row_maps_every_char_to_its_cell() {
    let line = row("abc", false);
    let translated = translate_line_with_columns(&line).unwrap();
    assert_eq!(translated.text, "abc");
    assert_eq!(translated.columns, vec![0, 1, 2, 3]);
}

#[test]
fn translate_blank_chars_become_spaces_and_empty_row_has_zero_column() {
    let line = BufferRow::new(vec![BufferCell::new("", 1), BufferCell::new("x", 1)], false);
    let translated = translate_line_with_columns(&line).unwrap();
    assert_eq!(translated.text, " x");
    assert_eq!(translated.columns, vec![0, 1, 2]);

    let empty = BufferRow::new(Vec::new(), false);
    let translated = translate_line_with_columns(&empty).unwrap();
    assert_eq!(translated.text, "");
    assert_eq!(translated.columns, vec![0]);
}

#[test]
fn translate_skips_zero_width_tail_cells_and_keeps_wide_head_cells() {
    let line = BufferRow::new(
        vec![
            BufferCell::new("中", 2),
            BufferCell::new("", 0),
            BufferCell::new("a", 1),
            BufferCell::new("b", 1),
        ],
        false,
    );
    let translated = translate_line_with_columns(&line).unwrap();
    assert_eq!(translated.text, "中ab");
    assert_eq!(translated.columns, vec![0, 2, 3, 4]);
}

#[test]
fn translate_wide_char_at_the_end_sets_end_column_past_both_cells() {
    let line = BufferRow::new(
        vec![
            BufferCell::new("x", 1),
            BufferCell::new("中", 2),
            BufferCell::new("", 0),
        ],
        false,
    );
    let translated = translate_line_with_columns(&line).unwrap();
    assert_eq!(translated.text, "x中");
    assert_eq!(translated.columns, vec![0, 1, 3]);
}

#[test]
fn translate_multi_unit_chars_map_every_utf16_code_unit_to_the_same_cell() {
    // An emoji (surrogate pair, 2 UTF-16 units) in one cell.
    let line = BufferRow::new(
        vec![
            BufferCell::new("😀", 2),
            BufferCell::new("", 0),
            BufferCell::new("a", 1),
        ],
        false,
    );
    let translated = translate_line_with_columns(&line).unwrap();
    assert_eq!(translated.text, "😀a");
    assert_eq!(translated.columns, vec![0, 0, 2, 3]);
}

// ------------------------------------------------------------- soft wrapping

#[test]
fn soft_wrap_joins_continuation_rows_with_no_separator() {
    let rows = vec![row("src/long/pa", false), row("th/file.ts", true)];
    let logical = build_wrapped_logical_line(&rows, 2).unwrap();
    assert_eq!(logical.text, "src/long/path/file.ts");
    assert_eq!(logical.rows.len(), 2);
    assert_eq!(logical.rows[0].y, 0);
    assert_eq!(logical.rows[0].start_index, 0);
    assert!(!logical.rows[0].is_wrapped);
    assert_eq!(logical.rows[0].line_length, 11);
    assert_eq!(logical.rows[1].y, 1);
    assert_eq!(logical.rows[1].start_index, 11);
    assert!(logical.rows[1].is_wrapped);
    assert_eq!(logical.rows[1].line_length, 10);
    assert_eq!(
        logical.fingerprint,
        "0:0:11:src/long/pa\0src/long/pa\n1:1:10:th/file.ts\0th/file.ts"
    );
}

#[test]
fn requesting_any_row_of_a_soft_wrapped_line_yields_the_same_logical_line() {
    let rows = vec![row("aa", false), row("bb", true), row("cc", true)];
    let from_first = build_wrapped_logical_line(&rows, 1).unwrap();
    let from_middle = build_wrapped_logical_line(&rows, 2).unwrap();
    let from_last = build_wrapped_logical_line(&rows, 3).unwrap();
    assert_eq!(from_first.text, "aabbcc");
    assert_eq!(from_first, from_middle);
    assert_eq!(from_middle, from_last);
    assert_eq!(from_last.rows.len(), 3);
}

#[test]
fn soft_wrap_stops_at_a_non_wrapped_row_and_out_of_range_is_none() {
    let rows = vec![row("aa", false), row("bb", true), row("cc", false)];
    let logical = build_wrapped_logical_line(&rows, 3).unwrap();
    assert_eq!(logical.text, "cc");
    assert_eq!(logical.rows.len(), 1);
    assert_eq!(build_wrapped_logical_line(&rows, 4), None);
    assert_eq!(build_wrapped_logical_line(&rows, 0), None);
}

#[test]
fn soft_wrap_row_limit_is_200_rows() {
    let make = |n: usize| -> Vec<BufferRow> { (0..n).map(|i| row("x", i > 0)).collect() };
    let ok = make(200);
    let logical = build_wrapped_logical_line(&ok, 200).unwrap();
    assert_eq!(logical.rows.len(), 200);
    assert_eq!(logical.text.len(), 200);

    let too_many = make(201);
    assert_eq!(build_wrapped_logical_line(&too_many, 200), None);
}

#[test]
fn soft_wrap_char_limit_is_6000_utf16_units() {
    let ok = vec![row(&"a".repeat(6000), false)];
    let logical = build_wrapped_logical_line(&ok, 1).unwrap();
    assert_eq!(logical.text.len(), 6000);

    let too_many = vec![row(&"a".repeat(6001), false)];
    assert_eq!(build_wrapped_logical_line(&too_many, 1), None);

    // Split across two wrapped rows: 4000 + 2001 exceeds the ceiling.
    let rows = vec![row(&"a".repeat(4000), false), row(&"b".repeat(2001), true)];
    assert_eq!(build_wrapped_logical_line(&rows, 2), None);
}

// ------------------------------------------------------------- hard wrapping

#[test]
fn hard_wrapped_continuation_rows_are_joined_into_one_candidate() {
    let rows = vec![
        row("error in:", false),
        row("/home/user/very/long/", false),
        row("path/to/file.ts", false),
    ];
    let candidates = build_hard_wrapped_candidates(&rows, 3);
    let texts: Vec<&str> = candidates.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(
        texts,
        vec!["/home/user/very/long/path/to/file.ts", "path/to/file.ts",]
    );
    assert_eq!(candidates[0].rows.len(), 2);
    assert_eq!(candidates[0].rows[0].y, 1);
    assert_eq!(candidates[0].rows[1].y, 2);
    assert_eq!(candidates[0].rows[1].start_index, 21);
}

#[test]
fn hard_wrap_boundary_suffix_picks_up_the_next_rows_leading_fragment() {
    let rows = vec![
        row("prefix text", false),
        row("/a/b/c", false),
        row("/d.ts and then", false),
    ];
    let candidates = build_hard_wrapped_candidates(&rows, 3);
    assert_eq!(candidates.len(), 1, "{candidates:?}");
    assert_eq!(candidates[0].text, "/a/b/c/d.ts");
    assert_eq!(candidates[0].rows.len(), 2);
    assert_eq!(candidates[0].rows[0].y, 1);
    assert_eq!(candidates[0].rows[1].y, 2);
    assert_eq!(candidates[0].rows[1].start_index, 6);
    assert_eq!(candidates[0].rows[1].text, "/d.ts");
    assert_eq!(candidates[0].rows[1].columns, vec![0, 1, 2, 3, 4, 5]);
}

#[test]
fn incomplete_path_start_continues_into_next_row() {
    // A row that is only `C:` (incomplete start) picks up the next row's
    // leading fragment when it forms a valid path.
    let rows = vec![row("see", false), row("C:", false), row("/dir/a.ts", false)];
    let candidates = build_hard_wrapped_candidates(&rows, 3);
    // The whole-row and suffix readings of `C:` + `/dir/a.ts` agree, so the
    // dedupe in buildCandidateLogicalLines leaves one. Both texts equal C:/dir/a.ts.
    assert!(
        candidates.iter().any(|c| c.text == "C:/dir/a.ts"),
        "{candidates:?}"
    );
}

#[test]
fn hard_wrap_respects_the_eight_row_ceiling() {
    // 9 rows where rows 1..8 continue row 0; a candidate ending on row 8 can
    // only reach back 8 rows (row 1..=row 8), not to row 0.
    let mut rows = vec![row("/a", false)];
    for _ in 0..8 {
        rows.push(row("/b", false));
    }
    let candidates = build_hard_wrapped_candidates(&rows, 9);
    assert!(
        candidates.iter().any(|c| c.rows.len() == 8),
        "{:?}",
        candidates
            .iter()
            .map(|c| (c.text.clone(), c.rows.len()))
            .collect::<Vec<_>>()
    );
    assert!(candidates.iter().all(|c| c.rows.len() <= 8));
}

#[test]
fn hard_wrap_of_missing_or_zero_line_is_empty() {
    let rows = vec![row("src/a.ts", false)];
    assert!(build_hard_wrapped_candidates(&rows, 0).is_empty());
    assert!(build_hard_wrapped_candidates(&rows, 9).is_empty());
    let empty: Vec<BufferRow> = Vec::new();
    assert!(build_hard_wrapped_candidates(&empty, 1).is_empty());
}

#[test]
fn candidate_lines_dedupe_hard_and_soft_readings_and_keep_order() {
    let rows = vec![
        row("error in:", false),
        row("/home/user/very/long/", false),
        row("path/to/file.ts", false),
    ];
    let candidates = build_candidate_logical_lines(&rows, 3);
    let texts: Vec<&str> = candidates.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(
        texts,
        vec!["/home/user/very/long/path/to/file.ts", "path/to/file.ts",]
    );
    // Fingerprints are stable across repeated derivations.
    let again = build_candidate_logical_lines(&rows, 3);
    let fp1: Vec<&str> = candidates.iter().map(|c| c.fingerprint.as_str()).collect();
    let fp2: Vec<&str> = again.iter().map(|c| c.fingerprint.as_str()).collect();
    assert_eq!(fp1, fp2);
}

#[test]
fn candidate_lines_include_soft_wrapped_reading_for_a_wrapped_path() {
    let rows = vec![row("src/long/pa", false), row("th/file.ts", true)];
    let candidates = build_candidate_logical_lines(&rows, 2);
    let texts: Vec<&str> = candidates.iter().map(|c| c.text.as_str()).collect();
    assert!(texts.contains(&"src/long/path/file.ts"), "{texts:?}");
    // The full two-row reading is first (longest rows.length).
    assert_eq!(candidates[0].text, "src/long/path/file.ts");
}

#[test]
fn blank_rows_are_skipped_by_trim() {
    let rows = vec![row("   ", false), row("src/a.ts", false)];
    let candidates = build_hard_wrapped_candidates(&rows, 2);
    assert!(candidates.iter().any(|c| c.text == "src/a.ts"));
    // The blank first row does not start a path.
    assert!(candidates.iter().all(|c| !c.text.trim().is_empty()));
}

// ---------------------------------------------------- logical -> buffer range

#[test]
fn map_index_bias_start_prefers_the_row_that_ends_at_the_boundary() {
    let rows = vec![row("src/long/pa", false), row("th/file.ts", true)];
    let logical = build_wrapped_logical_line(&rows, 2).unwrap();
    // Start bias at boundary 11 -> belongs to the row that STARTS there.
    assert_eq!(
        map_index_to_buffer(&logical, 11, Bias::Start),
        Some(pos(0, 2))
    );
    // End bias at boundary 11 -> belongs to the row that ENDS there.
    assert_eq!(
        map_index_to_buffer(&logical, 11, Bias::End),
        Some(pos(11, 1))
    );
}

#[test]
fn map_index_clamps_to_row_columns() {
    let rows = vec![row("abc", false)];
    let logical = build_wrapped_logical_line(&rows, 1).unwrap();
    assert_eq!(
        map_index_to_buffer(&logical, 0, Bias::Start),
        Some(pos(0, 1))
    );
    assert_eq!(
        map_index_to_buffer(&logical, 3, Bias::Start),
        Some(pos(3, 1))
    );
    assert_eq!(map_index_to_buffer(&logical, 3, Bias::End), Some(pos(3, 1)));
    assert_eq!(map_index_to_buffer(&logical, 99, Bias::Start), None);
}

#[test]
fn range_for_produces_one_based_start_and_exclusive_end() {
    let rows = vec![row("src/a.ts", false)];
    let logical = build_wrapped_logical_line(&rows, 1).unwrap();
    let r = range_for(&logical, 0, 8).unwrap();
    assert_eq!(r, range(1, 1, 8, 1));

    let mid = range_for(&logical, 4, 8).unwrap();
    assert_eq!(mid, range(5, 1, 8, 1));
}

#[test]
fn range_for_spans_soft_wrapped_rows_with_wide_char_columns() {
    let rows = vec![
        BufferRow::new(
            vec![
                BufferCell::new("中", 2),
                BufferCell::new("", 0),
                BufferCell::new("a", 1),
                BufferCell::new("b", 1),
            ],
            false,
        ),
        row("cd", true),
    ];
    let logical = build_wrapped_logical_line(&rows, 2).unwrap();
    assert_eq!(logical.text, "中abcd");
    assert_eq!(logical.rows[1].start_index, 3);
    assert_eq!(
        map_index_to_buffer(&logical, 3, Bias::Start),
        Some(pos(0, 2))
    );
    assert_eq!(map_index_to_buffer(&logical, 3, Bias::End), Some(pos(4, 1)));
    let r = range_for(&logical, 0, 5).unwrap();
    assert_eq!(r, range(1, 1, 2, 2));
}

#[test]
fn range_for_returns_none_for_out_of_range_indexes() {
    let rows = vec![row("abc", false)];
    let logical = build_wrapped_logical_line(&rows, 1).unwrap();
    assert_eq!(range_for(&logical, 0, 99), None);
    assert_eq!(range_for(&logical, 99, 100), None);
}

// ----------------------------------------------------------- overlap & choice

#[test]
fn ranges_overlap_uses_half_open_bounds_per_row() {
    assert!(ranges_overlap(&range(1, 1, 5, 1), &range(3, 1, 6, 1)));
    // Adjacent ranges touch at x=5 but do not overlap.
    assert!(!ranges_overlap(&range(1, 1, 5, 1), &range(5, 1, 8, 1)));
    assert!(!ranges_overlap(&range(5, 1, 8, 1), &range(1, 1, 5, 1)));
    // Adjacent rows: row 1 ending at y=2 starting x<=... vs row 2 starting x=1.
    assert!(ranges_overlap(&range(1, 1, 5, 2), &range(1, 2, 3, 2)));
    assert!(ranges_overlap(&range(1, 1, 5, 2), &range(4, 1, 8, 3)));
}

#[test]
fn prefer_longest_keeps_longest_readings_without_overlap_in_reading_order() {
    let candidates = vec![
        cand(1, 1, 4, 1, "abc"),
        cand(3, 1, 7, 1, "defg"),
        cand(7, 1, 10, 1, "hij"),
    ];
    let selected = prefer_longest_non_overlapping_links(&candidates);
    let texts: Vec<&str> = selected.iter().map(|c| c.display_text.as_str()).collect();
    assert_eq!(texts, vec!["defg", "hij"]);
    // Reading order is by start y then start x.
    assert_eq!(selected[0].range.start, pos(3, 1));
    assert_eq!(selected[1].range.start, pos(7, 1));
}

#[test]
fn prefer_longest_ties_go_to_the_earlier_start_and_rows_sort_by_position() {
    let candidates = vec![
        cand(5, 2, 8, 2, "row2"),
        cand(1, 3, 4, 3, "row3"),
        cand(1, 1, 4, 1, "row1"),
    ];
    let selected = prefer_longest_non_overlapping_links(&candidates);
    let texts: Vec<&str> = selected.iter().map(|c| c.display_text.as_str()).collect();
    assert_eq!(texts, vec!["row1", "row2", "row3"]);

    // Equal length overlapping: earlier start wins.
    let tie = vec![
        cand(5, 1, 8, 1, "later"),
        cand(1, 1, 4, 1, "earlier"),
        cand(3, 1, 6, 1, "middle"),
    ];
    let selected = prefer_longest_non_overlapping_links(&tie);
    let texts: Vec<&str> = selected.iter().map(|c| c.display_text.as_str()).collect();
    assert_eq!(texts, vec!["earlier", "later"]);
}

#[test]
fn prefer_longest_keeps_disjoint_links_across_rows_and_empty_input() {
    let candidates = vec![cand(1, 1, 4, 1, "a.ts"), cand(1, 2, 6, 2, "b.ts")];
    let selected = prefer_longest_non_overlapping_links(&candidates);
    assert_eq!(selected.len(), 2);
    assert!(prefer_longest_non_overlapping_links::<Cand>(&[]).is_empty());
}

#[test]
fn comparison_key_for_folds_windows_and_unc_but_not_posix() {
    assert_eq!(comparison_key_for("C:/Users/X/a.ts"), "c:/users/x/a.ts");
    assert_eq!(
        comparison_key_for("//Server/Share/A.ts"),
        "//server/share/a.ts"
    );
    assert_eq!(comparison_key_for("/Home/X"), "/Home/X");
    assert_eq!(comparison_key_for("relative/Path.ts"), "relative/Path.ts");
}
