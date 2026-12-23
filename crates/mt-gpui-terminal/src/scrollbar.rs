//! Scrollbar / scroll-to-bottom indicator geometry and hit testing.
//!
//! The terminal paints a slim scrollbar when there is scrollback and a
//! "jump to bottom" button while scrolled up. Geometry is pure so it can be
//! unit-tested without a window; `element.rs` paints it and `view.rs` routes
//! clicks to `Terminal::scroll*`.

/// Width of the scrollbar gutter in logical pixels (matches the 8px CSS thumb).
pub const SCROLLBAR_WIDTH: f64 = 8.0;
/// Radius/inset from the right edge.
pub const SCROLLBAR_INSET: f64 = 2.0;
/// Minimum thumb height in logical pixels.
pub const MIN_THUMB_HEIGHT: f64 = 20.0;
/// Size of the scroll-to-bottom button in logical pixels.
pub const JUMP_BUTTON: f64 = 18.0;
/// Minimum total lines before the scrollbar is shown at all.
pub const MIN_SCROLLBAR_LINES: usize = 2;

/// Painted geometry in host-relative logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarGeometry {
    /// Gutter x position.
    pub track_x: f64,
    /// Full scroll track height (viewport height).
    pub track_height: f64,
    /// Thumb top, relative to the track.
    pub thumb_top: f64,
    /// Thumb height.
    pub thumb_height: f64,
    /// Jump-to-bottom button square (present while `display_offset > 0`),
    /// positioned above the bottom edge, in host-relative pixels.
    pub jump_button: Option<JumpButtonRect>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JumpButtonRect {
    pub x: f64,
    pub y: f64,
    pub size: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollbarHit {
    /// Click on the jump-to-bottom button.
    JumpToBottom,
    /// Click on the thumb: drag (caller may jump proportionally).
    Thumb,
    /// Click above the thumb: page up.
    PageUp,
    /// Click below the thumb (on the track): page down.
    PageDown,
}

/// Compute scrollbar geometry for a terminal of `rows` visible rows with
/// `history_size` scrollback lines, scrolled up by `display_offset`.
/// Returns `None` when there is nothing to scroll (no scrollback and already at
/// the bottom).
pub fn scrollbar_geometry(
    host_width: f64,
    host_height: f64,
    rows: usize,
    history_size: usize,
    display_offset: usize,
) -> Option<ScrollbarGeometry> {
    if rows == 0 || host_height <= 0.0 || host_width <= 0.0 {
        return None;
    }
    let total = history_size.saturating_add(rows);
    if history_size == 0 || total < MIN_SCROLLBAR_LINES {
        return None;
    }
    let track_height = host_height;
    let ratio = rows as f64 / total as f64;
    let thumb_height = (track_height * ratio).max(MIN_THUMB_HEIGHT.min(track_height));
    let travel = (track_height - thumb_height).max(0.0);
    // offset 0 = bottom (thumb at bottom); offset history_size = top (thumb at 0).
    let frac = display_offset.min(history_size) as f64 / history_size.max(1) as f64;
    let thumb_top = travel * (1.0 - frac);
    let track_x = host_width - SCROLLBAR_WIDTH - SCROLLBAR_INSET;
    let jump_button = if display_offset > 0 && host_height > JUMP_BUTTON + 4.0 {
        Some(JumpButtonRect {
            x: host_width - JUMP_BUTTON - SCROLLBAR_INSET,
            y: host_height - JUMP_BUTTON - SCROLLBAR_INSET,
            size: JUMP_BUTTON,
        })
    } else {
        None
    };
    Some(ScrollbarGeometry {
        track_x,
        track_height,
        thumb_top,
        thumb_height,
        jump_button,
    })
}

/// Hit-test a host-relative pointer against the scrollbar geometry.
pub fn hit_test(
    geometry: &ScrollbarGeometry,
    pointer_x: f64,
    pointer_y: f64,
    host_width: f64,
) -> Option<ScrollbarHit> {
    if let Some(button) = geometry.jump_button {
        if pointer_x >= button.x
            && pointer_x <= button.x + button.size
            && pointer_y >= button.y
            && pointer_y <= button.y + button.size
        {
            return Some(ScrollbarHit::JumpToBottom);
        }
    }
    let gutter_right = geometry.track_x + SCROLLBAR_WIDTH;
    // Hit area is widened toward the right edge so an 8px thumb is reachable.
    if pointer_x < geometry.track_x - 2.0 || pointer_x > host_width.max(gutter_right) {
        return None;
    }
    if pointer_y < 0.0 || pointer_y > geometry.track_height {
        return None;
    }
    let thumb_bottom = geometry.thumb_top + geometry.thumb_height;
    if pointer_y >= geometry.thumb_top && pointer_y <= thumb_bottom {
        Some(ScrollbarHit::Thumb)
    } else if pointer_y < geometry.thumb_top {
        Some(ScrollbarHit::PageUp)
    } else {
        Some(ScrollbarHit::PageDown)
    }
}

/// Absolute buffer line shown at the top of the viewport for a drag/click at
/// `pointer_y` on the track (proportional scroll).
pub fn offset_for_track_y(geometry: &ScrollbarGeometry, pointer_y: f64, history_size: usize) -> usize {
    let travel = (geometry.track_height - geometry.thumb_height).max(0.0);
    if travel <= 0.0 || history_size == 0 {
        return 0;
    }
    let center = pointer_y - geometry.thumb_height / 2.0;
    let frac_from_top = (center / travel).clamp(0.0, 1.0);
    let offset = ((1.0 - frac_from_top) * history_size as f64).round() as usize;
    offset.min(history_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_scrollback_means_no_scrollbar() {
        assert!(scrollbar_geometry(800.0, 600.0, 24, 0, 0).is_none());
        assert!(scrollbar_geometry(0.0, 600.0, 24, 100, 0).is_none());
        assert!(scrollbar_geometry(800.0, 0.0, 24, 100, 0).is_none());
    }

    #[test]
    fn thumb_moves_from_bottom_to_top_with_display_offset() {
        let bottom = scrollbar_geometry(800.0, 480.0, 24, 96, 0).unwrap();
        let top = scrollbar_geometry(800.0, 480.0, 24, 96, 96).unwrap();
        assert!(bottom.thumb_top > top.thumb_top);
        let travel = bottom.track_height - bottom.thumb_height;
        assert!((top.thumb_top - 0.0).abs() < 0.001);
        assert!((bottom.thumb_top - travel).abs() < 0.001);
        assert!(bottom.thumb_height >= MIN_THUMB_HEIGHT);
        assert!(bottom.jump_button.is_none());
        assert!(top.jump_button.is_some());
    }

    #[test]
    fn hit_test_detects_button_thumb_and_track() {
        let geo = scrollbar_geometry(800.0, 480.0, 24, 96, 48).unwrap();
        let x = geo.track_x + 1.0;
        let thumb_y = geo.thumb_top + geo.thumb_height / 2.0;
        assert_eq!(hit_test(&geo, x, thumb_y, 800.0), Some(ScrollbarHit::Thumb));
        if geo.thumb_top > 5.0 {
            assert_eq!(
                hit_test(&geo, x, geo.thumb_top - 1.0, 800.0),
                Some(ScrollbarHit::PageUp)
            );
        }
        let below = geo.thumb_top + geo.thumb_height + 1.0;
        if below < geo.track_height {
            assert_eq!(hit_test(&geo, x, below, 800.0), Some(ScrollbarHit::PageDown));
        }
        let button = geo.jump_button.unwrap();
        assert_eq!(
            hit_test(&geo, button.x + 1.0, button.y + 1.0, 800.0),
            Some(ScrollbarHit::JumpToBottom)
        );
        assert_eq!(hit_test(&geo, 10.0, thumb_y, 800.0), None);
        assert_eq!(hit_test(&geo, x, -1.0, 800.0), None);
    }

    #[test]
    fn track_y_maps_to_proportional_offset() {
        let geo = scrollbar_geometry(800.0, 480.0, 24, 96, 0).unwrap();
        assert_eq!(offset_for_track_y(&geo, geo.track_height, 96), 0);
        assert_eq!(offset_for_track_y(&geo, 0.0, 96), 96);
        let mid = offset_for_track_y(&geo, geo.track_height / 2.0, 96);
        assert!(mid > 30 && mid < 66, "mid offset = {mid}");
        // No travel (thumb as tall as the track) cannot scroll.
        assert_eq!(offset_for_track_y(&geo, 100.0, 0), 0);
    }
}
