//! Port of `tests/test-tab-width.ts` plus boundary checks.

use mt_workspace_model::tab_width::*;

fn cap(widths: &[f64], available: f64) -> Option<f64> {
    tab_width_cap_default(widths, available)
}

#[test]
fn a_row_that_already_fits_is_left_alone() {
    assert_eq!(cap(&[120.0, 90.0, 75.0], 400.0), None);
}

#[test]
fn an_exact_fit_is_also_left_alone() {
    assert_eq!(cap(&[120.0, 90.0, 75.0], 285.0), None);
}

#[test]
fn an_empty_bar_needs_no_ceiling() {
    assert_eq!(cap(&[], 0.0), None);
}

#[test]
fn short_chips_keep_their_width_while_long_ones_compress() {
    let got = cap(&[50.0, 300.0, 300.0], 400.0);
    assert_eq!(got, Some(175.0));
    let used = 50.0 + 300.0f64.min(got.unwrap()) * 2.0;
    assert_eq!(used, 400.0);
}

#[test]
fn equally_long_chips_all_land_on_the_same_ceiling() {
    let got = cap(&[300.0, 300.0, 300.0], 500.0);
    assert_eq!(got, Some(166.0));
    assert!((got.unwrap() * 3.0) <= 500.0);
}

#[test]
fn the_ceiling_never_drops_below_the_readable_floor() {
    assert_eq!(cap(&[300.0, 300.0], 100.0), Some(TAB_MIN_WIDTH));
    assert_eq!(cap(&[300.0], 1.0), Some(TAB_MIN_WIDTH));
    assert_eq!(cap(&[300.0], -40.0), Some(TAB_MIN_WIDTH));
}

#[test]
fn a_cap_above_the_floor_always_fits_the_space_it_was_asked_to_fit() {
    let cases: [(&[f64], f64); 4] = [
        (&[300.0, 300.0, 300.0], 700.0),
        (&[180.0, 240.0, 90.0, 310.0], 690.0),
        (&[100.6, 100.6, 100.6], 250.0),
        (&[74.0, 75.0, 76.0, 200.0], 300.0),
    ];
    for (widths, available) in cases {
        let got = cap(widths, available);
        assert!(got.is_some(), "widths={widths:?} available={available}");
        let cap_value = got.unwrap();
        if cap_value <= TAB_MIN_WIDTH {
            continue;
        }
        let used: f64 = widths.iter().map(|w| w.min(cap_value)).sum();
        assert!(used <= available, "{used} > {available} at cap {cap_value}");
    }
}

#[test]
fn the_guard_can_fail_a_ceiling_above_the_answer_overflows() {
    let widths = [300.0, 300.0, 300.0];
    assert_eq!(cap(&widths, 700.0), Some(233.0));
    assert!(widths.iter().sum::<f64>() > 700.0);
}

#[test]
fn custom_min_width_is_respected() {
    assert_eq!(tab_width_cap(&[300.0, 300.0], 100.0, 40.0), Some(50.0));
    assert_eq!(tab_width_cap(&[300.0, 300.0], 10.0, 40.0), Some(40.0));
}

#[test]
fn fractional_available_floors_the_cap() {
    assert_eq!(cap(&[100.0, 100.0], 150.5), Some(75.0));
    assert_eq!(cap(&[100.0, 100.0], 149.9), Some(74.0));
}

#[test]
fn unsorted_input_is_sorted_for_the_water_filling_pass() {
    assert_eq!(cap(&[300.0, 50.0, 300.0], 400.0), Some(175.0));
}
