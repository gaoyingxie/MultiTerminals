//! Window geometry restore/validation helpers.
//!
//! `workspace.json` stores the window's x/y/width/height/maximized in logical
//! pixels. A saved position may come from a monitor that is no longer attached,
//! so restore clamps (or centers) instead of opening off-screen; capture keeps
//! the last normal rect when the window is maximized so un-maximizing restores
//! the floating size, exactly like the 0.9.9 main process.

use mt_core::types::WindowBounds;

/// Minimum window size enforced by `WindowOptions` and by restore clamping.
pub const MIN_WIDTH: f64 = 720.0;
pub const MIN_HEIGHT: f64 = 440.0;
/// Default size for a fresh workspace.
pub const DEFAULT_WIDTH: f64 = 1280.0;
pub const DEFAULT_HEIGHT: f64 = 820.0;

/// A display's usable rectangle in logical pixels, together with its scale factor
/// so mixed-DPI multi-monitor setups compare positions in physical desktop space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub scale_factor: f64,
}

impl ScreenRect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            x,
            y,
            w,
            h,
            scale_factor: 1.0,
        }
    }

    pub fn with_scale(x: f64, y: f64, w: f64, h: f64, scale_factor: f64) -> Self {
        let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        Self {
            x,
            y,
            w,
            h,
            scale_factor,
        }
    }

    fn contains_point(&self, x: f64, y: f64) -> bool {
        x >= self.x && x <= self.x + self.w && y >= self.y && y <= self.y + self.h
    }

    fn contains_physical_point(&self, px: f64, py: f64) -> bool {
        let s = self.scale_factor;
        let ax = self.x * s;
        let ay = self.y * s;
        px >= ax && px <= ax + self.w * s && py >= ay && py <= ay + self.h * s
    }
}

/// Where the window should open, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowPlacement {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub maximized: bool,
    pub scale_factor: Option<f64>,
}

impl WindowPlacement {
    pub fn to_bounds(&self) -> WindowBounds {
        WindowBounds {
            x: Some(self.x),
            y: Some(self.y),
            width: self.width,
            height: self.height,
            maximized: self.maximized,
            scale_factor: self.scale_factor,
        }
    }
}

fn finite_positive(value: f64) -> Option<f64> {
    if value.is_finite() && value > 0.0 {
        Some(value)
    } else {
        None
    }
}

fn screen_intersects_saved(
    screen: &ScreenRect,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    saved_scale: Option<f64>,
) -> bool {
    let s = screen.scale_factor;
    let origin_scale = saved_scale.unwrap_or(s);
    let physical_x = x * origin_scale;
    let physical_y = y * origin_scale;
    let ax = screen.x * s;
    let ay = screen.y * s;
    let aw = screen.w * s;
    let ah = screen.h * s;
    physical_x < ax + aw - 40.0 * s
        && physical_x + width * s > ax + 40.0 * s
        && physical_y < ay + ah - 20.0 * s
        && physical_y + height * s > ay
}

/// Resolve saved bounds onto the current displays.
///
/// - missing/invalid size falls back to the default, clamped to the primary screen;
/// - a saved x/y that intersects any screen (in physical desktop coordinates when
///   mixed-DPI scale factors are present) is kept (clamped so the titlebar stays
///   reachable), otherwise the window is centered on the primary screen;
/// - maximized opens maximized with the clamped restore size.
pub fn resolve_placement(saved: &WindowBounds, screens: &[ScreenRect]) -> WindowPlacement {
    let primary = screens.first().copied().unwrap_or(ScreenRect::new(
        0.0,
        0.0,
        DEFAULT_WIDTH.max(MIN_WIDTH),
        DEFAULT_HEIGHT.max(MIN_HEIGHT),
    ));
    let usable_w = if primary.w.is_finite() && primary.w > 0.0 {
        primary.w
    } else {
        DEFAULT_WIDTH
    };
    let usable_h = if primary.h.is_finite() && primary.h > 0.0 {
        primary.h
    } else {
        DEFAULT_HEIGHT
    };

    let mut width = finite_positive(saved.width)
        .unwrap_or(DEFAULT_WIDTH)
        .max(MIN_WIDTH)
        .min(usable_w.max(MIN_WIDTH));
    let mut height = finite_positive(saved.height)
        .unwrap_or(DEFAULT_HEIGHT)
        .max(MIN_HEIGHT)
        .min(usable_h.max(MIN_HEIGHT));
    if width <= 0.0 || !width.is_finite() {
        width = MIN_WIDTH;
    }
    if height <= 0.0 || !height.is_finite() {
        height = MIN_HEIGHT;
    }

    let saved_x = saved.x.filter(|v| v.is_finite());
    let saved_y = saved.y.filter(|v| v.is_finite());
    let saved_scale = saved.scale_factor.and_then(finite_positive);

    let on_screen = match (saved_x, saved_y) {
        (Some(x), Some(y)) => screens
            .iter()
            .any(|screen| screen_intersects_saved(screen, x, y, width, height, saved_scale)),
        _ => false,
    };

    let (x, y, resolved_scale) = if on_screen {
        let (mut x, mut y) = (saved_x.unwrap_or(primary.x), saved_y.unwrap_or(primary.y));
        // Clamp the origin so the title bar stays inside the screen it belongs to.
        let host = screens
            .iter()
            .find(|s| {
                let origin_scale = saved_scale.unwrap_or(s.scale_factor);
                s.contains_physical_point(
                    x * origin_scale + width * s.scale_factor / 2.0,
                    y * origin_scale + 10.0 * s.scale_factor,
                )
            })
            .or_else(|| screens.iter().find(|s| s.contains_point(x + width / 2.0, y + 10.0)))
            .or_else(|| {
                screens
                    .iter()
                    .find(|s| screen_intersects_saved(s, x, y, width, height, saved_scale))
            })
            .or_else(|| screens.first())
            .copied()
            .unwrap_or(primary);
        x = x.clamp(
            host.x - (width - 80.0).max(0.0),
            host.x + (host.w - 80.0).max(0.0),
        );
        y = y.clamp(host.y, host.y + (host.h - 40.0).max(0.0));
        (x, y, saved_scale.or(Some(host.scale_factor)))
    } else {
        (
            primary.x + ((primary.w - width) / 2.0),
            primary.y + ((primary.h - height) / 2.0),
            Some(primary.scale_factor),
        )
    };

    WindowPlacement {
        x,
        y,
        width,
        height,
        maximized: saved.maximized,
        scale_factor: resolved_scale,
    }
}

/// Merge an observed window rect into the persisted bounds.
///
/// When `maximized` is true the observed rect is the maximized screen rectangle,
/// so the previous normal rect (x/y/width/height) is kept while the maximized
/// flag flips — otherwise un-maximizing would restore a full-screen "floating"
/// window. Scale factor is preserved from the previous record.
pub fn merge_captured(
    previous: &WindowBounds,
    observed: Option<(f64, f64, f64, f64)>,
    maximized: bool,
) -> WindowBounds {
    merge_captured_with_scale(previous, observed, maximized, None)
}

/// Merge an observed window rect and display scale factor into persisted bounds.
pub fn merge_captured_with_scale(
    previous: &WindowBounds,
    observed: Option<(f64, f64, f64, f64)>,
    maximized: bool,
    scale_factor: Option<f64>,
) -> WindowBounds {
    let mut next = previous.clone();
    next.maximized = maximized;
    if let Some(scale) = scale_factor.and_then(finite_positive) {
        next.scale_factor = Some(scale);
    }
    if maximized {
        return next;
    }
    if let Some((x, y, w, h)) = observed {
        if w.is_finite() && h.is_finite() && w >= MIN_WIDTH && h >= MIN_HEIGHT {
            next.x = Some(x);
            next.y = Some(y);
            next.width = w;
            next.height = h;
        } else if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            next.x = Some(x);
            next.y = Some(y);
            next.width = w.max(MIN_WIDTH);
            next.height = h.max(MIN_HEIGHT);
        }
    }
    next
}

/// Whether the saved window has a visible origin on any of the displays.
pub fn saved_position_on_screen(saved: &WindowBounds, screens: &[ScreenRect]) -> bool {
    let Some(x) = saved.x else { return false };
    let Some(y) = saved.y else { return false };
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    screens.iter().any(|screen| {
        let points = [
            (x, y),
            (x + saved.width, y),
            (x, y + saved.height),
            (x + saved.width, y + saved.height),
        ];
        points.iter().any(|(px, py)| screen.contains_point(*px, *py))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> Vec<ScreenRect> {
        vec![ScreenRect::new(0.0, 0.0, 1920.0, 1040.0)]
    }

    #[test]
    fn saved_placement_on_screen_is_restored() {
        let saved = WindowBounds {
            x: Some(100.0),
            y: Some(80.0),
            width: 1200.0,
            height: 800.0,
            maximized: false,
            scale_factor: Some(1.25),
        };
        let p = resolve_placement(&saved, &screen());
        assert_eq!((p.x, p.y), (100.0, 80.0));
        assert_eq!((p.width, p.height), (1200.0, 800.0));
        assert!(!p.maximized);
        assert!(saved_position_on_screen(&saved, &screen()));
    }

    #[test]
    fn off_screen_position_is_centered_on_primary() {
        let saved = WindowBounds {
            x: Some(-5000.0),
            y: Some(9000.0),
            width: 1200.0,
            height: 800.0,
            maximized: false,
            scale_factor: None,
        };
        let p = resolve_placement(&saved, &screen());
        assert_eq!(p.x, (1920.0 - 1200.0) / 2.0);
        assert_eq!(p.y, (1040.0 - 800.0) / 2.0);
        assert!(!saved_position_on_screen(&saved, &screen()));
    }

    #[test]
    fn missing_position_is_centered_but_keeps_size() {
        let saved = WindowBounds::default();
        let p = resolve_placement(&saved, &screen());
        assert_eq!((p.width, p.height), (DEFAULT_WIDTH, DEFAULT_HEIGHT));
        assert_eq!(p.x, (1920.0 - DEFAULT_WIDTH) / 2.0);
    }

    #[test]
    fn tiny_or_invalid_size_is_clamped_to_minimum() {
        let saved = WindowBounds {
            x: Some(0.0),
            y: Some(0.0),
            width: 100.0,
            height: f64::NAN,
            maximized: false,
            scale_factor: None,
        };
        let p = resolve_placement(&saved, &screen());
        assert_eq!(p.width, MIN_WIDTH);
        assert_eq!(p.height, DEFAULT_HEIGHT);
    }

    #[test]
    fn oversized_window_is_clamped_to_the_display() {
        let saved = WindowBounds {
            x: Some(0.0),
            y: Some(0.0),
            width: 9000.0,
            height: 9000.0,
            maximized: false,
            scale_factor: None,
        };
        let p = resolve_placement(&saved, &screen());
        assert_eq!(p.width, 1920.0);
        assert_eq!(p.height, 1040.0);
    }

    #[test]
    fn maximized_keeps_restore_size() {
        let saved = WindowBounds {
            x: Some(50.0),
            y: Some(50.0),
            width: 1000.0,
            height: 700.0,
            maximized: true,
            scale_factor: Some(1.0),
        };
        let p = resolve_placement(&saved, &screen());
        assert!(p.maximized);
        assert_eq!((p.width, p.height), (1000.0, 700.0));
    }

    #[test]
    fn capture_while_maximized_keeps_the_last_normal_rect() {
        let previous = WindowBounds {
            x: Some(10.0),
            y: Some(20.0),
            width: 1400.0,
            height: 900.0,
            maximized: false,
            scale_factor: Some(1.5),
        };
        let next = merge_captured(&previous, Some((0.0, 0.0, 1920.0, 1040.0)), true);
        assert!(next.maximized);
        assert_eq!(next.x, Some(10.0));
        assert_eq!((next.width, next.height), (1400.0, 900.0));
        assert_eq!(next.scale_factor, Some(1.5));
    }

    #[test]
    fn capture_while_windowed_updates_rect_and_clears_maximized() {
        let previous = WindowBounds {
            x: Some(10.0),
            y: Some(20.0),
            width: 1400.0,
            height: 900.0,
            maximized: true,
            scale_factor: Some(1.25),
        };
        let next = merge_captured(&previous, Some((200.0, 150.0, 1100.0, 780.0)), false);
        assert!(!next.maximized);
        assert_eq!(next.x, Some(200.0));
        assert_eq!(next.y, Some(150.0));
        assert_eq!((next.width, next.height), (1100.0, 780.0));
        assert_eq!(next.scale_factor, Some(1.25));
    }

    #[test]
    fn bad_observed_rect_is_ignored() {
        let previous = WindowBounds::default();
        let next = merge_captured(&previous, Some((f64::NAN, 0.0, -1.0, 0.0)), false);
        assert_eq!(next.width, previous.width);
        assert_eq!(next.height, previous.height);
        let zero = merge_captured(&previous, None, false);
        assert_eq!(zero, previous);
    }

    #[test]
    fn second_monitor_position_is_kept() {
        let screens = vec![
            ScreenRect::new(0.0, 0.0, 1920.0, 1040.0),
            ScreenRect::new(1920.0, 0.0, 2560.0, 1400.0),
        ];
        let saved = WindowBounds {
            x: Some(2400.0),
            y: Some(100.0),
            width: 1200.0,
            height: 800.0,
            maximized: false,
            scale_factor: None,
        };
        let p = resolve_placement(&saved, &screens);
        assert_eq!((p.x, p.y), (2400.0, 100.0));
        assert!(saved_position_on_screen(&saved, &screens));
    }

    #[test]
    fn origin_clamps_when_only_a_sliver_is_on_screen() {
        let saved = WindowBounds {
            x: Some(1900.0),
            y: Some(1030.0),
            width: 1000.0,
            height: 700.0,
            maximized: false,
            scale_factor: None,
        };
        let p = resolve_placement(&saved, &screen());
        assert!(p.y <= 1000.0, "title bar must remain reachable: {}", p.y);
        assert!(p.x <= 1840.0);
    }

    #[test]
    fn minimum_window_size_matches_099_oracle() {
        assert_eq!(MIN_WIDTH, 720.0);
        assert_eq!(MIN_HEIGHT, 440.0);
    }

    #[test]
    fn mixed_dpi_positions_are_compared_in_physical_desktop_coordinates() {
        // P1-3 regression (ported from 0.9.91 src-tauri/src/window.rs):
        // Primary monitor: 1920x1080 @ 100% (physical 0..1920).
        // Secondary monitor to its right: 1920x1080 logical @ 200% (physical 1920..5760).
        let screens = vec![
            ScreenRect::with_scale(0.0, 0.0, 1920.0, 1080.0, 1.0),
            ScreenRect::with_scale(960.0, 0.0, 1920.0, 1080.0, 2.0),
        ];
        let saved = WindowBounds {
            x: Some(1200.0),
            y: Some(100.0),
            width: 1000.0,
            height: 700.0,
            maximized: false,
            scale_factor: Some(2.0),
        };
        let p = resolve_placement(&saved, &screens);
        assert_eq!((p.x, p.y), (1200.0, 100.0));
        assert_eq!(p.scale_factor, Some(2.0));
        assert_eq!(p.to_bounds().scale_factor, Some(2.0));

        let merged = merge_captured_with_scale(&saved, Some((1300.0, 120.0, 900.0, 600.0)), false, Some(1.5));
        assert_eq!(merged.scale_factor, Some(1.5));
    }
}
