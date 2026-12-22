//! Port of `tests/test-layout-tree.ts` plus JSON / boundary checks.

use mt_workspace_model::layout::*;
use mt_workspace_model::reorder::reorder;
use serde_json::json;
use std::collections::HashSet;

const A: &str = "A";
const B: &str = "B";
const C: &str = "C";

fn shape(node: Option<&PaneLayout>) -> String {
    match node {
        None => "none".to_string(),
        Some(PaneLayout::Leaf { tabs, active }) => format!("[{}|{}]", tabs.join(","), active),
        Some(PaneLayout::Split { dir, a, b, .. }) => {
            let d = match dir {
                PaneDir::Row => "row",
                PaneDir::Col => "col",
            };
            format!("{}({},{})", d, shape(Some(a)), shape(Some(b)))
        }
    }
}

fn alive(id: &str) -> bool {
    matches!(id, A | B | C)
}

fn ids<S: AsRef<str>>(items: &[S]) -> String {
    items.iter().map(|s| s.as_ref()).collect()
}

fn split_right(root: Option<&PaneLayout>, target: &str, session: &str) -> PaneLayout {
    split_with_tab(root, target, SplitSide::Right, session).unwrap()
}

fn tabs_in(tree: Option<&PaneLayout>) -> String {
    panes(
        tree,
        Box {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 100.0,
        },
    )
    .first()
    .map(|p| p.tabs.join(""))
    .unwrap_or_default()
}

// ------------------------------------------------------------------- adding

#[test]
fn the_first_terminal_makes_the_only_pane() {
    let tree = add_tab(None, None, A);
    assert_eq!(shape(tree.as_ref()), "[A|A]");
}

#[test]
fn a_later_one_becomes_a_tab_of_the_focused_pane_and_is_shown() {
    let root = leaf([A], None);
    let tree = add_tab(Some(&root), Some(A), B);
    assert_eq!(shape(tree.as_ref()), "[A,B|B]");
}

#[test]
fn a_terminal_that_is_already_a_tab_is_moved_never_duplicated() {
    let root = leaf([A, B], None);
    let tree = add_tab(Some(&root), Some(A), B);
    assert_eq!(shape(tree.as_ref()), "[A,B|B]");
    assert_eq!(all_tabs(tree.as_ref()), vec![A, B]);
}

#[test]
fn adding_to_a_pane_that_is_not_the_focused_one_leaves_the_shape_alone() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let tree = add_tab(Some(&two), Some(B), C);
    assert_eq!(shape(tree.as_ref()), "row([A|A],[B,C|C])");
}

// ------------------------------------------------------------------ ensuring

#[test]
fn a_terminal_that_is_already_a_tab_is_activated_not_moved() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let tree = ensure_tab(Some(&two), A, Some(B));
    assert_eq!(shape(tree.as_ref()), "row([A|A],[B|B])");
    assert_eq!(all_tabs(tree.as_ref()), vec![A, B]);
}

#[test]
fn activating_a_background_tab_of_a_two_tab_pane_keeps_both_tabs() {
    let root = leaf([A, B], None);
    let tree = ensure_tab(Some(&root), A, None);
    assert_eq!(shape(tree.as_ref()), "[A,B|A]");
}

#[test]
fn an_absent_terminal_lands_in_the_pane_prev_focus_names() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let tree = ensure_tab(Some(&two), C, Some(B));
    assert_eq!(shape(tree.as_ref()), "row([A|A],[B,C|C])");
}

#[test]
fn prev_focus_equal_to_the_session_being_added_is_ignored() {
    let root = leaf([A], None);
    let tree = ensure_tab(Some(&root), B, Some(B));
    assert_eq!(shape(tree.as_ref()), "[A,B|B]");
}

#[test]
fn a_prev_focus_that_is_no_longer_in_the_tree_is_ignored_not_a_crash() {
    let root = leaf([A], None);
    let tree = ensure_tab(Some(&root), B, Some("GONE"));
    assert_eq!(shape(tree.as_ref()), "[A,B|B]");
}

#[test]
fn a_null_prev_focus_falls_back_to_the_first_pane() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let tree = ensure_tab(Some(&two), C, None);
    assert_eq!(shape(tree.as_ref()), "row([A,C|C],[B|B])");
}

#[test]
fn an_empty_layout_gets_its_one_pane_whichever_focus_was_passed() {
    assert_eq!(shape(ensure_tab(None, A, None).as_ref()), "[A|A]");
    assert_eq!(shape(ensure_tab(None, A, Some("GONE")).as_ref()), "[A|A]");
}

#[test]
fn revealing_a_tab_never_duplicates_it_across_panes() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let tree = ensure_tab(Some(&two), A, Some(B));
    let tabs = all_tabs(tree.as_ref());
    assert_eq!(tabs, vec![A, B]);
    assert_eq!(tabs.iter().filter(|id| id.as_str() == A).count(), 1);
}

// --------------------------------------------------------------- activating

#[test]
fn the_active_tab_changes_the_tab_list_does_not() {
    let root = leaf([A, B], Some(B));
    let tree = activate_tab(Some(&root), A);
    assert_eq!(shape(tree.as_ref()), "[A,B|A]");
    assert_eq!(visible_sessions(tree.as_ref()), vec![A]);
}

#[test]
fn activating_an_unknown_session_is_a_no_op() {
    let root = leaf([A, B], Some(B));
    assert_eq!(activate_tab(Some(&root), "gone"), Some(root));
    assert_eq!(activate_tab(None, A), None);
}

// ------------------------------------------------------------------ splitting

#[test]
fn left_right_put_the_new_pane_in_the_matching_half() {
    let root = leaf([A], None);
    assert_eq!(
        shape(split_with_tab(Some(&root), A, SplitSide::Left, B).as_ref()),
        "row([B|B],[A|A])"
    );
    assert_eq!(
        shape(split_with_tab(Some(&root), A, SplitSide::Right, B).as_ref()),
        "row([A|A],[B|B])"
    );
    assert_eq!(
        shape(split_with_tab(Some(&root), A, SplitSide::Top, B).as_ref()),
        "col([B|B],[A|A])"
    );
    assert_eq!(
        shape(split_with_tab(Some(&root), A, SplitSide::Bottom, B).as_ref()),
        "col([A|A],[B|B])"
    );
}

#[test]
fn split_ratios_start_at_half() {
    let root = leaf([A], None);
    let tree = split_with_tab(Some(&root), A, SplitSide::Right, B).unwrap();
    match tree {
        PaneLayout::Split { dir, ratio, .. } => {
            assert_eq!(dir, PaneDir::Row);
            assert_eq!(ratio, 0.5);
        }
        _ => panic!("expected split"),
    }
}

#[test]
fn splitting_with_a_tab_that_is_already_somewhere_moves_it() {
    let root = leaf([A, B], Some(B));
    let tree = split_with_tab(Some(&root), A, SplitSide::Left, B);
    assert_eq!(shape(tree.as_ref()), "row([B|B],[A|A])");
    assert_eq!(all_tabs(tree.as_ref()), vec![B, A]);
}

#[test]
fn every_tab_lives_in_exactly_one_pane() {
    let root = leaf([A, B], Some(B));
    let tree = split_with_tab(Some(&root), A, SplitSide::Left, B);
    let mut tabs = all_tabs(tree.as_ref());
    tabs.sort();
    assert_eq!(tabs, vec![A, B]);
}

// --------------------------------------------------------------------- moving

#[test]
fn the_moved_tab_joins_the_other_pane_and_is_shown() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let tree = move_tab(Some(&two), B, A);
    assert_eq!(shape(tree.as_ref()), "[A,B|B]");
    assert_eq!(
        panes(
            tree.as_ref(),
            Box {
                x: 0.0,
                y: 0.0,
                w: 100.0,
                h: 100.0
            }
        )
        .len(),
        1
    );
}

#[test]
fn moving_to_the_pane_it_is_already_in_changes_nothing() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let once = move_tab(Some(&two), B, A).unwrap();
    let twice = move_tab(Some(&once), B, A);
    assert_eq!(shape(twice.as_ref()), shape(Some(&once)));
    assert_eq!(twice, Some(once.clone()));

    let pair = leaf([A, B], Some(B));
    assert_eq!(shape(move_tab(Some(&pair), A, A).as_ref()), "[A,B|B]");
}

#[test]
fn moving_an_unknown_tab_or_unknown_target_is_a_no_op() {
    let root = leaf([A, B], None);
    assert_eq!(move_tab(Some(&root), "gone", A), Some(root.clone()));
    assert_eq!(move_tab(Some(&root), A, "gone"), Some(root));
    assert_eq!(move_tab(None, A, B), None);
}

// -------------------------------------------------------------------- reorder

#[test]
fn moving_down_lands_one_slot_past_the_target_not_on_it() {
    let root = leaf([A, B, C], None);
    assert_eq!(tabs_in(reorder_tab(Some(&root), A, 2).as_ref()), "BAC");
    assert_eq!(tabs_in(reorder_tab(Some(&root), A, 3).as_ref()), "BCA");
}

#[test]
fn moving_up_is_the_plain_insert() {
    let root = leaf([A, B, C], None);
    assert_eq!(tabs_in(reorder_tab(Some(&root), C, 0).as_ref()), "CAB");
    assert_eq!(tabs_in(reorder_tab(Some(&root), C, 1).as_ref()), "ACB");
}

#[test]
fn reordering_a_background_tab_does_not_show_it() {
    let root = leaf([A, B, C], Some(A));
    let tree = reorder_tab(Some(&root), C, 0);
    assert_eq!(shape(tree.as_ref()), "[C,A,B|A]");
}

#[test]
fn reordering_inside_one_pane_leaves_the_rest_of_the_tree_alone() {
    let root = leaf([A, B], None);
    let two = split_right(Some(&root), A, C);
    assert_eq!(shape(Some(&two)), "row([A,B|A],[C|C])");
    let tree = reorder_tab(Some(&two), B, 0);
    assert_eq!(shape(tree.as_ref()), "row([B,A|A],[C|C])");
}

#[test]
fn the_two_positions_a_tab_already_occupies_change_nothing() {
    let tree = leaf([A, B, C], Some(B));
    assert_eq!(reorder_tab(Some(&tree), B, 1), Some(tree.clone()));
    assert_eq!(reorder_tab(Some(&tree), B, 2), Some(tree.clone()));
}

#[test]
fn a_stale_tab_id_is_a_no_op_not_a_crash() {
    let tree = leaf([A, B], None);
    assert_eq!(reorder_tab(Some(&tree), "gone", 0), Some(tree.clone()));
    assert_eq!(reorder_tab(None, A, 0), None);
}

#[test]
fn reorder_tab_agrees_with_reorder_case_for_case() {
    let ids3 = [A, B, C];
    let tree = leaf(ids3, None);
    for from in 0..3usize {
        for to in 0..=3isize {
            let got = tabs_in(reorder_tab(Some(&tree), ids3[from], to).as_ref());
            let want = ids(&reorder(&ids3, from, to));
            assert_eq!(got, want, "from={from} to={to}");
        }
    }
}

// -------------------------------------------------------------------- closing

#[test]
fn closing_a_background_tab_keeps_the_pane_and_hands_it_nothing() {
    let root = leaf([A, B], Some(A));
    let result = close_tab(Some(&root), B);
    assert_eq!(shape(result.root.as_ref()), "[A|A]");
    assert_eq!(result.heir, None);
}

#[test]
fn closing_the_active_tab_shows_its_neighbour() {
    let root = leaf([A, B], Some(B));
    let result = close_tab(Some(&root), B);
    assert_eq!(shape(result.root.as_ref()), "[A|A]");
    assert_eq!(result.heir.as_deref(), Some(A));
}

#[test]
fn closing_the_active_middle_tab_hands_focus_to_the_next_tab() {
    let root = leaf([A, B, C], Some(B));
    let result = close_tab(Some(&root), B);
    assert_eq!(shape(result.root.as_ref()), "[A,C|C]");
    assert_eq!(result.heir.as_deref(), Some(C));
}

#[test]
fn closing_the_last_tab_of_a_pane_folds_it_into_its_sibling() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let result = close_tab(Some(&two), B);
    assert_eq!(shape(result.root.as_ref()), "[A|A]");
    assert_eq!(result.heir.as_deref(), Some(A));
}

#[test]
fn and_the_same_two_levels_down() {
    let a = leaf([A], None);
    let b = split_right(Some(&a), A, B);
    let deep = split_with_tab(Some(&b), B, SplitSide::Bottom, C).unwrap();
    assert_eq!(shape(Some(&deep)), "row([A|A],col([B|B],[C|C]))");
    let result = close_tab(Some(&deep), C);
    assert_eq!(shape(result.root.as_ref()), "row([A|A],[B|B])");
    assert_eq!(result.heir.as_deref(), Some(B));
}

#[test]
fn removing_a_pane_never_aliases_its_sibling_into_both_halves() {
    let a = leaf([A], None);
    let b = split_right(Some(&a), A, B);
    let deep = split_with_tab(Some(&b), B, SplitSide::Bottom, C).unwrap();
    let root = close_tab(Some(&deep), C).root.unwrap();
    match &root {
        PaneLayout::Split { a, b, .. } => assert_ne!(a, b),
        _ => panic!("expected split"),
    }
    assert_eq!(shape(Some(&root)), "row([A|A],[B|B])");
}

#[test]
fn closing_the_last_tab_of_the_last_pane_empties_the_layout() {
    let root = leaf([A], None);
    let result = close_tab(Some(&root), A);
    assert_eq!(result.root, None);
    assert_eq!(result.heir, None);
}

#[test]
fn closing_an_unknown_session_is_a_no_op() {
    let root = leaf([A], None);
    let result = close_tab(Some(&root), "gone");
    assert_eq!(result.root, Some(root));
    assert_eq!(result.heir, None);
    let none = close_tab(None, A);
    assert_eq!(none.root, None);
    assert_eq!(none.heir, None);
}

// ------------------------------------------------------------------ geometry

#[test]
fn a_lone_pane_fills_the_pane_area_and_wears_a_tab_bar() {
    let root = leaf([A], None);
    let list = panes(
        Some(&root),
        Box {
            x: 0.0,
            y: 0.0,
            w: 1000.0,
            h: 800.0,
        },
    );
    let pane = &list[0];
    assert_eq!(pane.pane.x, 0.0);
    assert_eq!(pane.pane.y, TOP_INSET);
    assert_eq!(TOP_INSET, 0.0);
    assert_eq!(pane.pane.w, 1000.0);
    assert_eq!(pane.pane.h, 800.0 - TOP_INSET - PANE_GAP);
    assert_eq!(pane.head.h, PANE_HEAD_H);
    assert_eq!(pane.head.x, 0.0);
    assert_eq!(pane.r#box.y, TOP_INSET + PANE_HEAD_H);
    assert_eq!(pane.r#box.h, pane.pane.h - PANE_HEAD_H);
    assert_eq!(pane.path, "");
}

#[test]
fn the_pane_head_is_what_touches_the_window_top_not_a_gap() {
    let root = leaf([A], None);
    let list = panes(
        Some(&root),
        Box {
            x: 0.0,
            y: 0.0,
            w: 1000.0,
            h: 800.0,
        },
    );
    let pane = &list[0];
    assert_eq!(pane.head.y, 0.0);
    assert_eq!(pane.r#box.y, PANE_HEAD_H);
}

#[test]
fn a_box_too_short_for_a_tab_bar_gives_it_all_to_the_terminal() {
    let root = leaf([A], None);
    let list = panes(
        Some(&root),
        Box {
            x: 0.0,
            y: 0.0,
            w: 400.0,
            h: 70.0,
        },
    );
    let pane = &list[0];
    // 70 - PANE_GAP = 58 < PANE_HEAD_H + 40 (78)
    assert_eq!(pane.head.h, 0.0);
    assert_eq!(pane.r#box.h, pane.pane.h);
    assert_eq!(pane.r#box.y, pane.pane.y);
}

#[test]
fn a_split_leaves_exactly_one_gap_between_the_two_panes() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let list = panes(
        Some(&two),
        Box {
            x: 0.0,
            y: 0.0,
            w: 1000.0,
            h: 800.0,
        },
    );
    let (left, right) = (&list[0], &list[1]);
    assert_eq!(right.pane.x - (left.pane.x + left.pane.w), PANE_GAP);
    assert_eq!(left.pane.w, right.pane.w);
    assert_eq!(left.path, "a");
    assert_eq!(right.path, "b");
}

#[test]
fn the_divider_sits_on_the_boundary_and_owns_the_split_box() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let divs = divider_rects(
        Some(&two),
        Box {
            x: 0.0,
            y: 0.0,
            w: 1000.0,
            h: 800.0,
        },
    );
    let divider = &divs[0];
    assert_eq!(divider.dir, PaneDir::Row);
    assert_eq!(divider.area.w, 1000.0);
    assert_eq!(divider.x, 500.0 - PANE_GAP / 2.0);
    assert_eq!(split_at(Some(&two), "").unwrap().dir, PaneDir::Row);
    assert_eq!(divider.path, "");
}

#[test]
fn the_divider_spans_the_panes_it_separates_top_inset_included() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let box_ = Box {
        x: 0.0,
        y: 0.0,
        w: 1000.0,
        h: 800.0,
    };
    let divider = &divider_rects(Some(&two), box_)[0];
    let list = panes(Some(&two), box_);
    let (left, right) = (&list[0], &list[1]);
    assert_eq!(divider.area.y, left.pane.y);
    assert_eq!(divider.area.h, left.pane.h);
    assert_eq!(left.pane.y, TOP_INSET);
    assert_eq!(right.pane.y, TOP_INSET);
    assert_eq!(divider.x + PANE_GAP / 2.0, right.pane.x - PANE_GAP / 2.0);
}

#[test]
fn divider_paths_address_nested_splits() {
    let a = leaf([A], None);
    let b = split_right(Some(&a), A, B);
    let deep = split_with_tab(Some(&b), B, SplitSide::Bottom, C).unwrap();
    let divs = divider_rects(
        Some(&deep),
        Box {
            x: 0.0,
            y: 0.0,
            w: 1000.0,
            h: 800.0,
        },
    );
    let paths: Vec<&str> = divs.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(paths, vec!["", "b"]);
    assert_eq!(divs[0].dir, PaneDir::Row);
    assert_eq!(divs[1].dir, PaneDir::Col);
    assert_eq!(split_at(Some(&deep), "b").unwrap().dir, PaneDir::Col);
    assert_eq!(split_at(Some(&deep), "a"), None);
    // Any step other than "a" walks into the b child, mirroring the TS `step === 'a' ? node.a : node.b`.
    assert_eq!(split_at(Some(&deep), "nonsense").unwrap().dir, PaneDir::Col);
}

#[test]
fn a_ratio_is_clamped_and_nan_does_not_survive() {
    let root = leaf([A], None);
    let two = split_with_tab(Some(&root), A, SplitSide::Right, B).unwrap();
    let tiny = set_ratio(Some(&two), "", 0.0).unwrap();
    let huge = set_ratio(Some(&two), "", 99.0).unwrap();
    let nan = set_ratio(Some(&two), "", f64::NAN).unwrap();
    match tiny {
        PaneLayout::Split { ratio, .. } => assert!(ratio > 0.0 && ratio < 1.0),
        _ => panic!(),
    }
    match huge {
        PaneLayout::Split { ratio, .. } => assert!(ratio <= 1.0),
        _ => panic!(),
    }
    match nan {
        PaneLayout::Split { ratio, .. } => assert!(ratio.is_finite()),
        _ => panic!(),
    }
    assert_eq!(set_ratio(None, "", 0.3), None);
    assert_eq!(set_ratio(Some(&root), "", 0.3), Some(root));
}

#[test]
fn set_ratio_reaches_a_nested_split_by_path() {
    let a = leaf([A], None);
    let b = split_right(Some(&a), A, B);
    let deep = split_with_tab(Some(&b), B, SplitSide::Bottom, C).unwrap();
    let updated = set_ratio(Some(&deep), "b", 0.25).unwrap();
    let info = split_at(Some(&updated), "b").unwrap();
    assert_eq!(info.ratio, 0.25);
    // Root split ratio is untouched.
    assert_eq!(split_at(Some(&updated), "").unwrap().ratio, 0.5);
    // A path that hits a leaf returns the tree unchanged.
    assert_eq!(set_ratio(Some(&deep), "a.x", 0.3), Some(deep.clone()));
    // Unknown head returns unchanged.
    assert_eq!(set_ratio(Some(&deep), "zz", 0.3), Some(deep));
}

#[test]
fn panes_and_dividers_are_empty_for_empty_or_degenerate_inputs() {
    assert!(panes(
        None,
        Box {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 100.0
        }
    )
    .is_empty());
    assert!(divider_rects(
        None,
        Box {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 100.0
        }
    )
    .is_empty());
    let root = leaf([A], None);
    assert!(panes(
        Some(&root),
        Box {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 100.0
        }
    )
    .is_empty());
    assert!(panes(
        Some(&root),
        Box {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 0.0
        }
    )
    .is_empty());
    assert!(divider_rects(
        Some(&root),
        Box {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 100.0
        }
    )
    .is_empty());
}

// --------------------------------------------------------------- persisting

#[test]
fn a_healthy_tree_survives_normalize_untouched() {
    let root = leaf([A, B], Some(B));
    let two = split_right(Some(&root), A, C);
    let value = serde_json::to_value(&two).unwrap();
    assert_eq!(shape(normalize(&value, alive).as_ref()), shape(Some(&two)));
}

#[test]
fn tabs_whose_session_is_gone_are_dropped_the_rest_kept() {
    let value = json!({ "kind": "leaf", "tabs": [A, "gone", B], "active": B });
    assert_eq!(shape(normalize(&value, alive).as_ref()), "[A,B|B]");
}

#[test]
fn a_pane_whose_every_tab_is_gone_folds_away() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, "gone");
    let value = serde_json::to_value(&two).unwrap();
    assert_eq!(shape(normalize(&value, alive).as_ref()), "[A|A]");
}

#[test]
fn an_active_tab_that_is_not_in_the_list_falls_back_to_the_first() {
    let value = json!({ "kind": "leaf", "tabs": [A, B], "active": "gone" });
    assert_eq!(shape(normalize(&value, alive).as_ref()), "[A,B|A]");
}

#[test]
fn an_empty_pane_is_not_a_pane() {
    let value = json!({ "kind": "leaf", "tabs": [], "active": "" });
    assert_eq!(normalize(&value, alive), None);
}

#[test]
fn a_session_named_twice_is_kept_once() {
    let value = json!({
        "kind": "split", "dir": "row", "ratio": 0.5,
        "a": { "kind": "leaf", "tabs": [A], "active": A },
        "b": { "kind": "leaf", "tabs": [A], "active": A }
    });
    assert_eq!(shape(normalize(&value, alive).as_ref()), "[A|A]");
}

#[test]
fn the_pre_tab_bar_shape_of_the_field_still_opens() {
    let value = json!({ "kind": "leaf", "sessionId": A });
    assert_eq!(shape(normalize(&value, alive).as_ref()), "[A|A]");
}

#[test]
fn junk_is_not_a_layout() {
    for junk in [
        json!(null),
        json!(42),
        json!("nope"),
        json!({}),
        json!({ "kind": "nope" }),
        json!({ "kind": "split", "dir": "sideways" }),
    ] {
        assert_eq!(normalize(&junk, alive), None, "{junk}");
    }
}

#[test]
fn normalize_keeps_non_string_tabs_out_and_defaults_bad_ratio() {
    let value = json!({
        "kind": "split", "dir": "row", "ratio": "not-a-number",
        "a": { "kind": "leaf", "tabs": [1, A, "", null, B], "active": 5 },
        "b": { "kind": "leaf", "tabs": [C], "active": C }
    });
    let tree = normalize(&value, alive).unwrap();
    match &tree {
        PaneLayout::Split { ratio, a, .. } => {
            assert_eq!(*ratio, 0.5);
            assert_eq!(shape(Some(a.as_ref())), "[A,B|A]");
        }
        _ => panic!("expected split"),
    }
}

#[test]
fn normalize_coerces_ratio_like_javascript_number() {
    let leaf_a = json!({ "kind": "leaf", "tabs": [A], "active": A });
    let leaf_b = json!({ "kind": "leaf", "tabs": [B], "active": B });
    let cases = [
        (json!(null), 0.08),      // Number(null) = 0 -> clamped to 0.08
        (json!(true), 0.92),      // Number(true) = 1 -> clamped to 0.92
        (json!("0.3"), 0.3),      // numeric string
        (json!("0x10"), 0.92),    // hex 16 -> clamped
        (json!([]), 0.08),        // Number([]) = 0
        (json!([0.5]), 0.5),      // single-element array
        (json!([1, 2]), 0.5),     // NaN -> 0.5
        (json!({}), 0.5),         // NaN -> 0.5
        (json!("Infinity"), 0.5), // non-finite -> 0.5
        (json!("-Infinity"), 0.5),
        (json!("infinity"), 0.5), // JS Number("infinity") is NaN, not inf
        (json!("inf"), 0.5),
        (json!("NaN"), 0.5),
    ];
    for (ratio, expected) in cases {
        let value = json!({
            "kind": "split", "dir": "row", "ratio": ratio,
            "a": leaf_a, "b": leaf_b
        });
        let tree = normalize(&value, alive).unwrap();
        match tree {
            PaneLayout::Split { ratio, .. } => assert_eq!(ratio, expected, "{value}"),
            _ => panic!(),
        }
    }
    // Missing ratio is Number(undefined) = NaN -> 0.5
    let value = json!({ "kind": "split", "dir": "row", "a": leaf_a, "b": leaf_b });
    let tree = normalize(&value, alive).unwrap();
    match tree {
        PaneLayout::Split { ratio, .. } => assert_eq!(ratio, 0.5),
        _ => panic!(),
    }
}

#[test]
fn json_matches_the_typescript_workspace_shape() {
    let single = leaf([A, B], Some(B));
    assert_eq!(
        serde_json::to_value(&single).unwrap(),
        json!({ "kind": "leaf", "tabs": ["A", "B"], "active": "B" })
    );

    let split = split_with_tab(Some(&single), A, SplitSide::Right, C).unwrap();
    assert_eq!(
        serde_json::to_value(&split).unwrap(),
        json!({
            "kind": "split", "dir": "row", "ratio": 0.5,
            "a": { "kind": "leaf", "tabs": ["A", "B"], "active": "B" },
            "b": { "kind": "leaf", "tabs": ["C"], "active": "C" }
        })
    );

    // A split missing `ratio` deserializes with the 0.5 fallback (the same
    // value normalize() gives for Number(undefined) -> NaN -> 0.5).
    let no_ratio = r#"{"kind":"split","dir":"row","a":{"kind":"leaf","tabs":["A"],"active":"A"},"b":{"kind":"leaf","tabs":["B"],"active":"B"}}"#;
    let parsed_no_ratio: PaneLayout = serde_json::from_str(no_ratio).unwrap();
    match parsed_no_ratio {
        PaneLayout::Split { ratio, .. } => assert_eq!(ratio, 0.5),
        _ => panic!("expected split"),
    }

    // PaneSide splits map onto SplitSide and Center is not a split direction.
    assert_eq!(PaneSide::Left.split_side(), Some(SplitSide::Left));
    assert_eq!(PaneSide::Center.split_side(), None);

    // Deserializing the exact TS JSON shape works and round-trips.
    let text = r#"{"kind":"split","dir":"col","ratio":0.3,"a":{"kind":"leaf","tabs":["A"],"active":"A"},"b":{"kind":"leaf","tabs":["B"],"active":"B"}}"#;
    let parsed: PaneLayout = serde_json::from_str(text).unwrap();
    assert_eq!(serde_json::to_string(&parsed).unwrap(), text);
    assert_eq!(normalize_json(text, alive), Some(parsed));

    // Pane geometry serializes `box` (not a renamed key).
    let root = leaf([A], None);
    let pane = &panes(
        Some(&root),
        Box {
            x: 0.0,
            y: 0.0,
            w: 100.0,
            h: 200.0,
        },
    )[0];
    let pane_json = serde_json::to_value(pane).unwrap();
    assert!(pane_json.get("box").is_some());
    assert_eq!(pane_json["path"], "");
}

#[test]
fn normalize_json_returns_none_for_invalid_json() {
    assert_eq!(normalize_json("{not json", alive), None);
    assert_eq!(normalize_json("null", alive), None);
}

// ------------------------------------------------------ per-project arrangements

#[test]
fn a_tree_with_nothing_foreign_comes_back_untouched() {
    let root = leaf([A, B], Some(B));
    let mine = split_right(Some(&root), A, C);
    let set: HashSet<String> = [A, B, C].iter().map(|s| s.to_string()).collect();
    let projected = project_layout(Some(&mine), &set);
    assert_eq!(projected, Some(mine));
}

#[test]
fn the_other_projects_tab_is_put_back_its_pane_folds_away() {
    let root = leaf([A, B], Some(B));
    let shared = split_right(Some(&root), A, C);
    let mine_ab: HashSet<String> = [A, B].iter().map(|s| s.to_string()).collect();
    let mine_c: HashSet<String> = [C].iter().map(|s| s.to_string()).collect();
    assert_eq!(
        shape(project_layout(Some(&shared), &mine_ab).as_ref()),
        "[A,B|B]"
    );
    assert_eq!(
        shape(project_layout(Some(&shared), &mine_c).as_ref()),
        "[C|C]"
    );
}

#[test]
fn both_arrangements_keep_the_shape_their_own_panes_had() {
    let shared = PaneLayout::Split {
        dir: PaneDir::Row,
        ratio: 0.4,
        a: leaf([A, B], Some(A)).into(),
        b: leaf([C], Some(C)).into(),
    };
    let ab: HashSet<String> = [A, B].iter().map(|s| s.to_string()).collect();
    let c: HashSet<String> = [C].iter().map(|s| s.to_string()).collect();
    assert_eq!(shape(Some(&shared)), "row([A,B|A],[C|C])");
    assert_eq!(
        shape(project_layout(Some(&shared), &ab).as_ref()),
        "[A,B|A]"
    );
    assert_eq!(shape(project_layout(Some(&shared), &c).as_ref()), "[C|C]");

    let both = PaneLayout::Split {
        dir: PaneDir::Col,
        ratio: 0.3,
        a: leaf([A], Some(A)).into(),
        b: leaf([B, C], Some(C)).into(),
    };
    let mine_ab: HashSet<String> = [A, B].iter().map(|s| s.to_string()).collect();
    let projected = project_layout(Some(&both), &mine_ab).unwrap();
    assert_eq!(shape(Some(&projected)), "col([A|A],[B|B])");
    match projected {
        PaneLayout::Split { ratio, .. } => assert_eq!(ratio, 0.3),
        _ => panic!(),
    }
}

#[test]
fn a_foreign_active_tab_does_not_leave_its_pane_showing_a_ghost() {
    let shared = leaf([A, B], Some(B));
    let mine_a: HashSet<String> = [A].iter().map(|s| s.to_string()).collect();
    assert_eq!(
        shape(project_layout(Some(&shared), &mine_a).as_ref()),
        "[A|A]"
    );
}

#[test]
fn a_project_with_nothing_in_the_tree_gets_nothing_back() {
    let root = leaf([A], None);
    let mine = split_right(Some(&root), A, B);
    let c: HashSet<String> = [C].iter().map(|s| s.to_string()).collect();
    assert_eq!(project_layout(Some(&mine), &c), None);
    assert_eq!(project_layout(None, &c), None);
}

#[test]
fn remove_sessions_detaches_each_tab_and_folds_empty_panes() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let ids: HashSet<String> = [B.to_string()].into_iter().collect();
    assert_eq!(shape(remove_sessions(Some(&two), &ids).as_ref()), "[A|A]");
    let both: HashSet<String> = [A.to_string(), B.to_string()].into_iter().collect();
    assert_eq!(remove_sessions(Some(&two), &both), None);
    assert_eq!(remove_sessions(None, &ids), None);
}

// ------------------------------------------------------------- book-keeping

#[test]
fn pane_path_of_finds_the_pane_a_tab_lives_in() {
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    assert_eq!(pane_path_of(Some(&two), A).as_deref(), Some("a"));
    assert_eq!(pane_path_of(Some(&two), B).as_deref(), Some("b"));
    assert_eq!(pane_path_of(Some(&two), "nope"), None);
    assert_eq!(pane_path_of(None, A), None);
    assert!(contains_session(Some(&two), A));
    assert!(!contains_session(Some(&two), "nope"));
    assert!(!contains_session(None, A));
    assert_eq!(pane_path_of(Some(&leaf([A], None)), A).as_deref(), Some(""));
}

#[test]
fn first_visible_is_the_first_pane_active_tab() {
    let root = leaf([A, B], Some(B));
    let tree = split_right(Some(&root), A, C);
    assert_eq!(first_visible(Some(&tree)).as_deref(), Some(B));
    assert_eq!(first_visible(None), None);
    assert_eq!(visible_sessions(Some(&tree)), vec![B, C]);
}

// ------------------------------------------------------------- leaving a split

#[test]
fn a_two_pane_split_names_the_other_pane() {
    let root = leaf([A], None);
    let tree = split_right(Some(&root), A, B);
    assert_eq!(sibling_pane(Some(&tree), A).unwrap().active, B);
    assert_eq!(sibling_pane(Some(&tree), B).unwrap().active, A);
    // The pane comes back whole, so the caller can address it by a tab.
    let sibling = sibling_pane(Some(&tree), A).unwrap();
    assert_eq!(sibling.tabs.len(), 1);
    assert_eq!(sibling.active, sibling.tabs[0]);
}

#[test]
fn a_pane_with_no_split_has_no_sibling() {
    let root = leaf([A, B], Some(A));
    assert_eq!(sibling_pane(Some(&root), A), None);
    assert_eq!(sibling_pane(None, A), None);
    assert_eq!(sibling_pane(Some(&leaf([A], None)), "nope"), None);
}

#[test]
fn the_sibling_is_the_one_whose_box_would_absorb_it_not_the_nearest_pane() {
    let a = leaf([A], None);
    let b = split_right(Some(&a), A, B);
    let tree = split_with_tab(Some(&b), B, SplitSide::Bottom, C).unwrap();
    assert_eq!(shape(Some(&tree)), "row([A|A],col([B|B],[C|C]))");
    assert_eq!(sibling_pane(Some(&tree), A).unwrap().active, B);
    assert_eq!(sibling_pane(Some(&tree), B).unwrap().active, C);
    assert_eq!(sibling_pane(Some(&tree), C).unwrap().active, B);
}

#[test]
fn leaf_active_must_be_member_and_falls_back_to_first() {
    let tree = leaf([A, B], Some("gone"));
    assert_eq!(shape(Some(&tree)), "[A,B|A]");
    assert_eq!(shape(Some(&leaf([A, B], Some(B)))), "[A,B|B]");
    assert_eq!(shape(Some(&leaf([A], None))), "[A|A]");
    assert_eq!(
        leaf(Vec::<String>::new(), None),
        PaneLayout::Leaf {
            tabs: vec![],
            active: String::new()
        }
    );
}

#[test]
fn set_ratio_round_trips_through_paths_for_all_dividers() {
    let a = leaf([A], None);
    let b = split_right(Some(&a), A, B);
    let deep = split_with_tab(Some(&b), B, SplitSide::Right, C).unwrap();
    // row([A|A], col? no: split_with_tab on B in right pane creates nested split under b)
    for (path, value) in [("", 0.4), ("b", 0.25)] {
        let updated = set_ratio(Some(&deep), path, value).unwrap();
        let info = split_at(Some(&updated), path).unwrap();
        assert_eq!(info.ratio, value, "path={path}");
    }
}

#[test]
fn panes_and_dividers_keep_zero_width_children_in_a_tiny_split() {
    // The TS collect()/walkDividers() do not drop children whose clamped box
    // width/height hits 0; only the top-level call rejects a degenerate input
    // box. Keep that behaviour for parity.
    let root = leaf([A], None);
    let two = split_right(Some(&root), A, B);
    let tiny = Box {
        x: 0.0,
        y: 0.0,
        w: 10.0,
        h: 200.0,
    };
    let list = panes(Some(&two), tiny);
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].pane.w, 0.0);
    assert_eq!(list[1].pane.w, 0.0);
    let divs = divider_rects(Some(&two), tiny);
    assert_eq!(divs.len(), 1);
    assert_eq!(divs[0].x, 5.0 - PANE_GAP / 2.0);
}

#[test]
fn split_ratio_is_clamped_for_geometry_as_well() {
    let root = PaneLayout::Split {
        dir: PaneDir::Row,
        ratio: 0.0,
        a: leaf([A], None).into(),
        b: leaf([B], None).into(),
    };
    let list = panes(
        Some(&root),
        Box {
            x: 0.0,
            y: 0.0,
            w: 1000.0,
            h: 800.0,
        },
    );
    // Clamped to MIN_RATIO = 0.08 -> boundary at x = 80, not x = 0.
    assert_eq!(list[0].pane.w, 80.0 - PANE_GAP / 2.0);
    assert_eq!(list[1].pane.x, 80.0 + PANE_GAP / 2.0);
}
