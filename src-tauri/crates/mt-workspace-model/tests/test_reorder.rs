//! Port of `tests/test-reorder.ts` plus boundary checks.

use mt_workspace_model::layout::Box;
use mt_workspace_model::reorder::*;

fn blocks() -> Vec<ProjectBlock> {
    vec![
        ProjectBlock {
            id: "A".into(),
            top: 0.0,
            bottom: 40.0,
        },
        ProjectBlock {
            id: "B".into(),
            top: 41.0,
            bottom: 81.0,
        },
        ProjectBlock {
            id: "C".into(),
            top: 82.0,
            bottom: 122.0,
        },
    ]
}

fn world() -> Box {
    Box {
        x: 0.0,
        y: 0.0,
        w: 258.0,
        h: 800.0,
    }
}

fn at(blocks: &[ProjectBlock], id: &str, y: f64, x: f64) -> String {
    match insertion_for(blocks, id, Point { x, y }, &world(), false) {
        None => "none".to_string(),
        Some(got) => format!("{}@{}", got.index, got.y),
    }
}

fn ids(items: &[ProjectBlock]) -> String {
    items.iter().map(|i| i.id.as_str()).collect()
}

// --- where a drop lands ---

#[test]
fn above_the_first_block_inserts_at_the_top() {
    let b = blocks();
    assert_eq!(at(&b, "C", 2.0, 100.0), "0@0");
    assert_eq!(at(&b, "C", 19.0, 100.0), "0@0");
}

#[test]
fn a_pointer_in_a_block_bottom_half_lands_after_that_block() {
    let b = blocks();
    assert_eq!(at(&b, "C", 21.0, 100.0), "1@40.5");
    assert_eq!(at(&b, "A", 65.0, 100.0), "2@81.5");
}

#[test]
fn below_the_last_block_goes_to_the_end() {
    let b = blocks();
    assert_eq!(at(&b, "A", 105.0, 100.0), "3@122");
    assert_eq!(at(&b, "A", 700.0, 100.0), "3@122");
}

#[test]
fn the_marker_sits_on_the_boundary_the_block_lands_on() {
    let b = blocks();
    assert_eq!(at(&b, "C", 1.0, 100.0), "0@0");
    assert_eq!(at(&b, "C", 21.0, 100.0), "1@40.5");
    assert_eq!(at(&b, "A", 65.0, 100.0), "2@81.5");
    assert_eq!(at(&b, "A", 105.0, 100.0), "3@122");
}

// --- the positions that are no move at all ---

#[test]
fn the_slot_a_block_already_occupies_is_not_a_destination() {
    let b = blocks();
    for y in [30.0, 45.0, 65.0] {
        assert_eq!(at(&b, "B", y, 100.0), "none", "B already there at y={y}");
    }
}

#[test]
fn but_a_block_can_be_moved_anywhere_else() {
    let b = blocks();
    assert_eq!(at(&b, "B", 5.0, 100.0), "0@0");
    assert_eq!(at(&b, "B", 105.0, 100.0), "3@122");
}

#[test]
fn dragging_outside_the_sidebar_is_not_a_drop() {
    let b = blocks();
    assert_eq!(at(&b, "A", 65.0, 300.0), "none");
    assert_eq!(at(&b, "A", -20.0, 100.0), "none");
    assert_eq!(at(&b, "A", 900.0, 100.0), "none");
    assert_eq!(at(&b, "A", 65.0, -5.0), "none");
}

#[test]
fn a_block_that_is_no_longer_in_the_list_has_nowhere_to_go() {
    let b = blocks();
    assert_eq!(
        insertion_for(&b, "gone", Point { x: 100.0, y: 100.0 }, &world(), false),
        None
    );
}

#[test]
fn an_empty_list_has_no_insertion_point() {
    assert_eq!(
        insertion_for(&[], "A", Point { x: 100.0, y: 100.0 }, &world(), false),
        None
    );
}

#[test]
fn world_boundaries_are_inclusive_and_midpoint_equality_is_strict() {
    let b = blocks();
    // Point exactly on the world's right/bottom edges is still inside.
    assert!(insertion_for(&b, "A", Point { x: 258.0, y: 800.0 }, &world(), false).is_some());
    assert!(insertion_for(&b, "C", Point { x: 0.0, y: 0.0 }, &world(), false).is_some());
    // Midpoint of A is 20: at exactly 20 the `<` comparison is false, so index 0.
    assert_eq!(at(&b, "C", 20.0, 100.0), "0@0");
    assert_eq!(at(&b, "C", 20.0001, 100.0), "1@40.5");
}

// --- the new order ---

#[test]
fn moving_down_lands_one_slot_past_the_target_not_on_it() {
    let b = blocks();
    assert_eq!(ids(&reorder(&b, 0, 2)), "BAC");
    assert_eq!(ids(&reorder(&b, 0, 3)), "BCA");
}

#[test]
fn moving_up_is_the_plain_insert() {
    let b = blocks();
    assert_eq!(ids(&reorder(&b, 2, 0)), "CAB");
    assert_eq!(ids(&reorder(&b, 2, 1)), "ACB");
}

#[test]
fn an_insertion_at_either_of_a_block_own_positions_changes_nothing() {
    let b = blocks();
    assert_eq!(ids(&reorder(&b, 1, 1)), "ABC");
    assert_eq!(ids(&reorder(&b, 1, 2)), "ABC");
}

#[test]
fn every_position_one_drag_can_reach_it_reaches() {
    let b = blocks();
    let mut seen: Vec<String> = Vec::new();
    for from in 0..3usize {
        for to in 0..=3isize {
            let order = ids(&reorder(&b, from, to));
            if !seen.contains(&order) {
                seen.push(order);
            }
        }
    }
    seen.sort();
    assert_eq!(seen, vec!["ABC", "ACB", "BAC", "BCA", "CAB"]);
}

#[test]
fn the_input_list_is_not_mutated() {
    let b = blocks();
    let before = ids(&b);
    let _ = reorder(&b, 0, 3);
    assert_eq!(ids(&b), before);
}

#[test]
fn reorder_handles_negative_and_out_of_range_to_like_splice() {
    let items = ["a", "b", "c"];
    // JS: next = [b,c]; splice(-5, 0, a) -> [a,b,c]
    assert_eq!(reorder(&items, 0, -5), vec!["a", "b", "c"]);
    // JS: next = [b,c]; splice(-1, 0, a) -> [b,a,c]
    assert_eq!(reorder(&items, 0, -1), vec!["b", "a", "c"]);
    // to beyond the end clamps to the end.
    assert_eq!(reorder(&items, 0, 99), vec!["b", "c", "a"]);
    // Out-of-range from is a safe no-op in Rust.
    assert_eq!(reorder(&items, 9, 0), vec!["a", "b", "c"]);
}

// --- a drop into a group the dragged project is not in ---

#[test]
fn index_0_is_a_real_insertion_in_a_foreign_list() {
    let b = blocks();
    let got = insertion_for(&b, "Z", Point { x: 100.0, y: 5.0 }, &world(), true).unwrap();
    assert_eq!(got.index, 0);
}

#[test]
fn every_gap_in_a_foreign_list_is_reachable() {
    let b = blocks();
    let got: Vec<usize> = [5.0, 60.0, 100.0, 130.0]
        .iter()
        .map(|y| {
            insertion_for(&b, "Z", Point { x: 100.0, y: *y }, &world(), true)
                .unwrap()
                .index
        })
        .collect();
    assert_eq!(got, vec![0, 1, 2, 3]);
}

#[test]
fn a_foreign_drop_over_an_empty_group_has_no_line_to_draw() {
    assert_eq!(
        insertion_for(&[], "Z", Point { x: 100.0, y: 100.0 }, &world(), true),
        None
    );
}

#[test]
fn an_id_that_is_not_in_the_list_is_still_nothing_when_the_drop_is_local() {
    let b = blocks();
    assert_eq!(
        insertion_for(&b, "Z", Point { x: 100.0, y: 5.0 }, &world(), false),
        None
    );
}

#[test]
fn a_foreign_drop_outside_the_sidebar_does_nothing() {
    let b = blocks();
    assert_eq!(
        insertion_for(&b, "Z", Point { x: 400.0, y: 5.0 }, &world(), true),
        None
    );
}

// --- which group the pointer is over ---

fn bands() -> Vec<WorkspaceBox> {
    vec![
        WorkspaceBox {
            id: "ws_a".into(),
            top: 0.0,
            bottom: 100.0,
            collapsed: false,
            count: 2,
        },
        WorkspaceBox {
            id: "ws_b".into(),
            top: 101.0,
            bottom: 127.0,
            collapsed: true,
            count: 1,
        },
    ]
}

fn group_at(bands: &[WorkspaceBox], y: f64) -> Option<String> {
    workspace_at(bands, Point { x: 100.0, y }, &world()).map(|b| b.id.clone())
}

#[test]
fn a_point_inside_a_band_belongs_to_that_band() {
    let bands = bands();
    assert_eq!(group_at(&bands, 0.0).as_deref(), Some("ws_a"));
    assert_eq!(group_at(&bands, 60.0).as_deref(), Some("ws_a"));
    assert_eq!(group_at(&bands, 126.0).as_deref(), Some("ws_b"));
}

#[test]
fn the_1px_gap_between_two_bands_goes_to_the_upper_one() {
    let bands = bands();
    assert_eq!(group_at(&bands, 100.5).as_deref(), Some("ws_a"));
}

#[test]
fn above_the_sidebar_is_outside_it_but_the_slack_below_the_last_band_is_not() {
    let bands = bands();
    assert_eq!(group_at(&bands, -20.0), None);
    assert_eq!(group_at(&bands, 400.0).as_deref(), Some("ws_b"));
}

#[test]
fn outside_the_sidebar_is_nothing_at_all() {
    let bands = bands();
    assert!(workspace_at(&bands, Point { x: 400.0, y: 60.0 }, &world()).is_none());
    assert!(workspace_at(&bands, Point { x: 100.0, y: 900.0 }, &world()).is_none());
}

#[test]
fn no_workspaces_at_all_is_nothing() {
    assert!(workspace_at(&[], Point { x: 100.0, y: 60.0 }, &world()).is_none());
}

#[test]
fn containment_wins_over_nearest_band() {
    let bands = vec![
        WorkspaceBox {
            id: "first".into(),
            top: 0.0,
            bottom: 100.0,
            collapsed: false,
            count: 0,
        },
        WorkspaceBox {
            id: "second".into(),
            top: 50.0,
            bottom: 200.0,
            collapsed: false,
            count: 0,
        },
    ];
    // First band containing the point wins (iteration order).
    assert_eq!(group_at(&bands, 60.0).as_deref(), Some("first"));
    // Point above every band goes to nearest (first).
    assert_eq!(group_at(&bands, 0.0).as_deref(), Some("first"));
}

// --- a drop in a pane tab bar ---

fn chips() -> Vec<TabChip> {
    vec![
        TabChip {
            id: "A".into(),
            left: 0.0,
            right: 90.0,
        },
        TabChip {
            id: "B".into(),
            left: 91.0,
            right: 181.0,
        },
        TabChip {
            id: "C".into(),
            left: 182.0,
            right: 272.0,
        },
    ]
}

fn chip_at(chips: &[TabChip], id: &str, x: f64) -> String {
    match tab_insertion_for(chips, id, x) {
        None => "none".to_string(),
        Some(got) => format!("{}@{}", got.index, got.x),
    }
}

#[test]
fn left_of_the_first_chip_inserts_at_the_top() {
    let c = chips();
    assert_eq!(chip_at(&c, "C", 2.0), "0@0");
    assert_eq!(chip_at(&c, "C", 44.0), "0@0");
}

#[test]
fn a_pointer_in_a_chip_right_half_lands_after_that_chip() {
    let c = chips();
    assert_eq!(chip_at(&c, "C", 46.0), "1@90.5");
    assert_eq!(chip_at(&c, "A", 137.0), "2@181.5");
}

#[test]
fn past_the_last_chip_goes_to_the_end() {
    let c = chips();
    assert_eq!(chip_at(&c, "A", 228.0), "3@272");
    assert_eq!(chip_at(&c, "A", 900.0), "3@272");
}

#[test]
fn the_line_sits_on_the_boundary_the_chip_lands_on() {
    let c = chips();
    assert_eq!(chip_at(&c, "C", 46.0), "1@90.5");
    assert_eq!(chip_at(&c, "A", 137.0), "2@181.5");
}

#[test]
fn the_slot_a_chip_already_occupies_is_not_a_destination() {
    let c = chips();
    for x in [50.0, 100.0, 137.0] {
        assert_eq!(chip_at(&c, "B", x), "none", "B already there at x={x}");
    }
    assert_eq!(chip_at(&c, "B", 5.0), "0@0");
    assert_eq!(chip_at(&c, "B", 240.0), "3@272");
}

#[test]
fn a_chip_that_is_not_in_this_bar_has_no_place_in_it() {
    let c = chips();
    assert_eq!(tab_insertion_for(&c, "Z", 50.0), None);
}

#[test]
fn a_bar_with_no_chips_drawn_yet_has_no_insertion_point() {
    assert_eq!(tab_insertion_for(&[], "A", 50.0), None);
}

#[test]
fn chip_midpoint_equality_is_strict() {
    let c = chips();
    // Midpoint of A is 45: at exactly 45 it does not count, index stays 0.
    assert_eq!(chip_at(&c, "C", 45.0), "0@0");
    assert_eq!(chip_at(&c, "C", 45.01), "1@90.5");
}
