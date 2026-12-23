//! How wide the chips in one pane's tab bar may be.
//!
//! Pure port of `src/renderer/tab-width.ts`.

/// The narrowest a chip may be compressed to.
pub const TAB_MIN_WIDTH: f64 = 64.0;

/// The max-width to put on every chip, or `None` when they already fit.
///
/// `available` is the width the chips themselves may occupy: the bar minus the
/// `+`, its margin and the gaps between chips. A water-filling pass keeps every
/// chip that is already narrower than the ceiling at its natural width, and
/// shrinks only the ones above it.
pub fn tab_width_cap(widths: &[f64], available: f64, min_width: f64) -> Option<f64> {
    if widths.is_empty() {
        return None;
    }

    let total: f64 = widths.iter().sum();
    if total <= available {
        return None;
    }

    let mut sorted = widths.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut used = 0.0f64;
    for i in 0..sorted.len() {
        let cap = (available - used) / (sorted.len() - i) as f64;
        if cap >= sorted[i] {
            used += sorted[i];
            continue;
        }
        return Some(min_width.max(cap.floor()));
    }

    // Every chip fit under the ceiling the loop found, which cannot happen after
    // the total check above. Keeping a floor is still safer than returning None:
    // an overflowed bar then scrolls instead of silently not compressing.
    Some(min_width)
}

/// `tabWidthCap` with the shipped `TAB_MIN_WIDTH` floor.
pub fn tab_width_cap_default(widths: &[f64], available: f64) -> Option<f64> {
    tab_width_cap(widths, available, TAB_MIN_WIDTH)
}
