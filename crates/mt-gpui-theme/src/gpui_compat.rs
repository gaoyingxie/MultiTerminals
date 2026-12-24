//! Thin compatibility buffer over high-churn GPUI 0.3 / `gpui-component` 1.0 /
//! `gpui-kit` 1.0 UI primitives.
//!
//! ## Why this module exists
//!
//! MultiTerminals currently pins `gpui = "0.3.0"`, `gpui-component = "1.0.0"`,
//! `gpui-kit = "1.0.0"`, and `rustc = "1.100.1"` (pinned by `tests/test-repo-invariants.mjs`).
//! Upstream GPUI 0.x and `gpui-component` frequently rename or reshape five
//! high-fanout UI seams:
//!
//! 1. **App bootstrap & window opening** — `gpui_kit::application()`,
//!    `gpui_kit::init(cx)`, `gpui_kit::open_window(..)`, `TitleBar::window_options()`,
//!    and `gpui::TitlebarOptions`.
//! 2. **Tooltip construction** — `gpui_component::tooltip::Tooltip::new(..).build(window, cx)`
//!    (formerly repeated 40+ times across views).
//! 3. **Icon construction & sizing** — `gpui_component::{Icon, IconNamed, Sizable}`
//!    and `gpui_kit::assets::IconName` vs `gpui_component::IconName`.
//! 4. **Input / Textarea construction** — `gpui_component::input::{Input, InputState,
//!    Textarea, TextareaState, InputEvent}` builder methods (`.placeholder`,
//!    `.auto_grow`, `.submit_on_enter`, `.appearance`, `.bordered`).
//! 5. **Floating overlays & modal scrims** — `gpui::deferred(gpui::anchored()..)`
//!    priority/snapping and `.occlude()` modal backdrops.
//!
//! Centralising these thin adapters in `mt-gpui-theme` keeps future GPUI /
//! `gpui-component` / `gpui-kit` upgrades focused here instead of turning into
//! shotgun edits across every feature crate. No new external dependencies are
//! introduced and `mt-gpui-shell` remains strictly UI-free.

use gpui::prelude::*;
use gpui::{
    anchored, deferred, div, point, px, Anchor, AnyElement, AnyView, AnyWindowHandle, App,
    AssetSource, Context, Entity, Hsla, IntoElement, Pixels, Point, Render, SharedString, Size,
    Task, TitlebarOptions, Window, WindowBounds, WindowOptions,
};
pub use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::tooltip::Tooltip;
pub use gpui_component::{Icon, IconName as ComponentIconName, IconNamed, Sizable, TitleBar};
pub use gpui_kit::assets::IconName as KitIconName;

use crate::theme::GraphiteTheme;

/// Upstream GPUI crate versions this buffer is verified against.
/// Keep in sync with `tests/test-repo-invariants.mjs`.
pub const PINNED_GPUI_VERSION: &str = "0.3.0";
pub const PINNED_GPUI_COMPONENT_VERSION: &str = "1.0.0";
pub const PINNED_GPUI_KIT_VERSION: &str = "1.0.0";

// ---------------------------------------------------------------------------
// 1. App bootstrap & window opening
// ---------------------------------------------------------------------------

/// Specification for a top-level GPUI window using `gpui-component`'s custom
/// `TitleBar` chrome.
///
/// Upstream coupling point: `gpui 0.3.0` (`WindowOptions`, `TitlebarOptions`,
/// `WindowBounds`) and `gpui-component 1.0.0` (`TitleBar::window_options()`,
/// `TitleBar::title_bar_options()`).
#[derive(Debug, Clone)]
pub struct TitlebarWindowSpec {
    pub title: SharedString,
    pub show: bool,
    pub bounds: Option<WindowBounds>,
    pub min_size: Option<Size<Pixels>>,
}

impl TitlebarWindowSpec {
    /// Start a visible titlebar window specification with the given title.
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            show: true,
            bounds: None,
            min_size: None,
        }
    }

    pub fn show(mut self, show: bool) -> Self {
        self.show = show;
        self
    }

    pub fn bounds(mut self, bounds: WindowBounds) -> Self {
        self.bounds = Some(bounds);
        self
    }

    pub fn min_size(mut self, min_size: Size<Pixels>) -> Self {
        self.min_size = Some(min_size);
        self
    }
}

/// Build [`WindowOptions`] pre-configured for `gpui_component::TitleBar`.
///
/// Upstream coupling point: `TitleBar::window_options()` and
/// `TitleBar::title_bar_options()` in `gpui-component 1.0.0`.
pub fn titlebar_window_options(spec: TitlebarWindowSpec) -> WindowOptions {
    let mut options = TitleBar::window_options();
    options.titlebar = Some(TitlebarOptions {
        title: Some(spec.title),
        ..TitleBar::title_bar_options()
    });
    options.show = spec.show;
    options.window_bounds = spec.bounds;
    options.window_min_size = spec.min_size;
    options.inactive_frame_interval = Some(std::time::Duration::from_millis(100));
    options
}

/// Launch the GPUI desktop application, register `assets`, initialize
/// `gpui-component` / `gpui-base`, and hand control to `on_ready`.
///
/// Upstream coupling point: `gpui_kit::application()` (moved out of `gpui` into
/// `gpui-platform` / `gpui-kit` in GPUI 0.3.0) and `gpui_kit::init(cx)`.
pub fn run_app<A: AssetSource>(assets: A, on_ready: impl FnOnce(&mut App) + 'static) {
    gpui_kit::application()
        .with_assets(assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            on_ready(cx);
        });
}

/// Open a top-level GPUI window wrapped in `gpui-kit`'s `Base::Root`.
///
/// Upstream coupling point: `gpui_kit::open_window` in `gpui-kit 1.0.0`.
pub fn open_root_window<V: Render>(
    options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> Task<gpui::Result<(AnyWindowHandle, Entity<V>)>> {
    gpui_kit::open_window(options, cx, build)
}

/// Construct a themed `gpui_component::TitleBar` matching MultiTerminals'
/// Graphite chrome contract.
///
/// Upstream coupling point: `gpui_component::TitleBar::new()`.
pub fn title_bar_chrome(theme: &GraphiteTheme, height_px: f32) -> TitleBar {
    TitleBar::new()
        .h(px(height_px.max(24.0)))
        .bg(theme.surface.to_hsla())
        .text_color(theme.fg.to_hsla())
        .border_b_1()
        .border_color(theme.rule_strong.to_hsla())
}

// ---------------------------------------------------------------------------
// 2. Tooltip construction
// ---------------------------------------------------------------------------

/// Build a single text tooltip view.
///
/// Upstream coupling point: `gpui_component::tooltip::Tooltip::new(..).build(window, cx)`.
pub fn build_tooltip(
    text: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    Tooltip::new(text.into()).build(window, cx)
}

/// Return a closure ready to pass to `.tooltip(tooltip_builder("..."))`.
///
/// Eliminates repeated `move |window, cx| Tooltip::new(text.clone()).build(window, cx)`
/// boilerplate across feature crates.
pub fn tooltip_builder(
    text: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label: SharedString = text.into();
    move |window, cx| build_tooltip(label.clone(), window, cx)
}

// ---------------------------------------------------------------------------
// 3. Icon construction & sizing
// ---------------------------------------------------------------------------

/// Construct a sized `gpui_component::Icon` from either `gpui_kit::assets::IconName`
/// or `gpui_component::IconName` (both implement [`IconNamed`]).
///
/// Upstream coupling point: `Icon::new` and `Sizable::with_size` in
/// `gpui-component 1.0.0`.
pub fn icon(name: impl IconNamed, size_px: f32) -> Icon {
    Icon::new(name).with_size(px(size_px.max(1.0)))
}

/// Construct a sized and tinted `gpui_component::Icon`.
pub fn colored_icon(name: impl IconNamed, size_px: f32, color: Hsla) -> Icon {
    icon(name, size_px).text_color(color)
}

/// Construct a sized and tinted `gpui_component::Icon` from an asset path
/// (e.g. `"icons/users.svg"`).
///
/// Upstream coupling point: `Icon::default().path(..)` in `gpui-component 1.0.0`.
pub fn svg_icon(path: impl Into<SharedString>, size_px: f32, color: Hsla) -> Icon {
    Icon::default()
        .path(path.into())
        .with_size(px(size_px.max(1.0)))
        .text_color(color)
}

// ---------------------------------------------------------------------------
// 4. Input & Textarea state / element construction
// ---------------------------------------------------------------------------

/// Configuration for creating a [`TextareaState`].
///
/// Upstream coupling point: `TextareaState::new(window, cx)` builder methods
/// (`.placeholder`, `.auto_grow`, `.submit_on_enter`) in `gpui-component 1.0.0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextAreaSpec {
    pub placeholder: SharedString,
    pub auto_grow: Option<(usize, usize)>,
    pub submit_on_enter: bool,
}

impl TextAreaSpec {
    pub fn new(placeholder: impl Into<SharedString>) -> Self {
        Self {
            placeholder: placeholder.into(),
            auto_grow: None,
            submit_on_enter: false,
        }
    }

    /// Enable vertical auto-grow, clamping to at least 1 row and `max_rows >= min_rows`.
    pub fn auto_grow(mut self, min_rows: usize, max_rows: usize) -> Self {
        let min = min_rows.max(1);
        let max = max_rows.max(min);
        self.auto_grow = Some((min, max));
        self
    }

    pub fn submit_on_enter(mut self, submit: bool) -> Self {
        self.submit_on_enter = submit;
        self
    }
}

/// Construct a single-line [`InputState`] with an optional placeholder.
///
/// Upstream coupling point: `InputState::new(window, cx).placeholder(..)`.
pub fn new_input_state(
    window: &mut Window,
    cx: &mut Context<InputState>,
    placeholder: impl Into<SharedString>,
) -> InputState {
    let placeholder: SharedString = placeholder.into();
    let state = InputState::new(window, cx);
    if placeholder.is_empty() {
        state
    } else {
        state.placeholder(placeholder)
    }
}

/// Construct a multi-line [`TextareaState`] from a [`TextAreaSpec`].
pub fn new_textarea_state(
    window: &mut Window,
    cx: &mut Context<TextareaState>,
    spec: TextAreaSpec,
) -> TextareaState {
    let mut state = TextareaState::new(window, cx);
    if !spec.placeholder.is_empty() {
        state = state.placeholder(spec.placeholder);
    }
    if spec.submit_on_enter {
        state = state.submit_on_enter(true);
    }
    if let Some((min_rows, max_rows)) = spec.auto_grow {
        state = state.auto_grow(min_rows, max_rows);
    }
    state
}

/// Compact small single-line input (used in dialogs and inline rename forms).
///
/// Upstream coupling point: `Input::new(state).small()`.
pub fn compact_input(state: &Entity<InputState>) -> Input {
    Input::new(state).small()
}

/// Graphite-styled 32px single-line text input (canvas bg, `rule_strong` border,
/// 4px radius).
///
/// Upstream coupling point: `Input::new(state).appearance(true).bordered(true)`.
pub fn themed_input(theme: &GraphiteTheme, state: &Entity<InputState>) -> Input {
    Input::new(state)
        .appearance(true)
        .bordered(true)
        .h(px(32.))
        .rounded(px(theme.metrics.radius))
        .border_1()
        .border_color(theme.rule_strong.to_hsla())
        .bg(theme.canvas.to_hsla())
        .text_size(px(12.5))
        .text_color(theme.fg.to_hsla())
}

/// Graphite-styled multi-line textarea (canvas bg, `rule_strong` border, 4px radius).
///
/// Upstream coupling point: `Textarea::new(state).appearance(true).bordered(true)`.
pub fn themed_textarea(
    theme: &GraphiteTheme,
    state: &Entity<TextareaState>,
    height_px: f32,
) -> Textarea {
    Textarea::new(state)
        .appearance(true)
        .bordered(true)
        .h(px(height_px.max(32.0)))
        .rounded(px(theme.metrics.radius))
        .border_1()
        .border_color(theme.rule_strong.to_hsla())
        .bg(theme.canvas.to_hsla())
        .text_size(px(12.5))
        .text_color(theme.fg.to_hsla())
}

// ---------------------------------------------------------------------------
// 5. Floating overlays & modal scrims
// ---------------------------------------------------------------------------

/// Positioning options for a deferred anchored overlay (dropdown, popover, menu).
///
/// Upstream coupling point: `gpui::deferred`, `gpui::anchored`, `gpui::Anchor`,
/// and `.snap_to_window_with_margin(..)` in GPUI 0.3.0.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatingOverlaySpec {
    pub anchor: Anchor,
    pub origin: Point<Pixels>,
    pub window_margin: f32,
    pub priority: usize,
}

impl FloatingOverlaySpec {
    /// Anchor a floating overlay at `(x, y)` with `Anchor::TopLeft`, 8px window
    /// margin, and priority 2.
    pub fn at(x: f32, y: f32) -> Self {
        Self {
            anchor: Anchor::TopLeft,
            origin: point(px(x), px(y)),
            window_margin: 8.0,
            priority: 2,
        }
    }

    pub fn anchor(mut self, anchor: Anchor) -> Self {
        self.anchor = anchor;
        self
    }

    pub fn window_margin(mut self, margin_px: f32) -> Self {
        self.window_margin = margin_px.max(0.0);
        self
    }

    pub fn priority(mut self, priority: usize) -> Self {
        self.priority = priority;
        self
    }
}

/// Render a floating overlay above the normal element tree, snapped inside the
/// window viewport with `spec.window_margin`.
pub fn floating_overlay(spec: FloatingOverlaySpec, content: impl IntoElement) -> AnyElement {
    deferred(
        anchored()
            .anchor(spec.anchor)
            .position(spec.origin)
            .snap_to_window_with_margin(px(spec.window_margin))
            .child(content),
    )
    .with_priority(spec.priority)
    .into_any_element()
}

/// Full-window centered modal backdrop that occludes pointer hit-testing behind
/// the active dialog card.
///
/// Upstream coupling point: `.occlude()` hit-testing contract in GPUI 0.3.0.
pub fn modal_scrim(theme: &GraphiteTheme) -> gpui::Div {
    div()
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.scrim.to_hsla())
        .occlude()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{size, Bounds};

    #[test]
    fn pinned_versions_match_gpui_03_stack() {
        assert_eq!(PINNED_GPUI_VERSION, "0.3.0");
        assert_eq!(PINNED_GPUI_COMPONENT_VERSION, "1.0.0");
        assert_eq!(PINNED_GPUI_KIT_VERSION, "1.0.0");
    }

    #[test]
    fn titlebar_window_options_propagates_spec_fields() {
        let bounds = WindowBounds::Windowed(Bounds {
            origin: point(px(100.), px(80.)),
            size: size(px(1200.), px(800.)),
        });
        let min_size = size(px(640.), px(480.));
        let opts = titlebar_window_options(
            TitlebarWindowSpec::new("Test Window")
                .show(false)
                .bounds(bounds)
                .min_size(min_size),
        );

        assert!(!opts.show);
        assert_eq!(opts.window_bounds, Some(bounds));
        assert_eq!(opts.window_min_size, Some(min_size));
        assert_eq!(opts.inactive_frame_interval, Some(std::time::Duration::from_millis(100)));
        let titlebar = opts
            .titlebar
            .as_ref()
            .expect("titlebar options should always be populated");
        assert_eq!(titlebar.title.as_deref(), Some("Test Window"));
        assert!(titlebar.appears_transparent);
    }

    #[test]
    fn titlebar_window_spec_defaults_to_visible_without_bounds() {
        let opts = titlebar_window_options(TitlebarWindowSpec::new("Default"));
        assert!(opts.show);
        assert_eq!(opts.window_bounds, None);
        assert_eq!(opts.window_min_size, None);
        assert_eq!(
            opts.titlebar.as_ref().and_then(|t| t.title.as_deref()),
            Some("Default")
        );
    }

    #[test]
    fn textarea_spec_clamps_auto_grow_bounds() {
        let spec = TextAreaSpec::new("Write something…")
            .auto_grow(0, 0)
            .submit_on_enter(true);
        assert_eq!(spec.placeholder.as_ref(), "Write something…");
        assert_eq!(spec.auto_grow, Some((1, 1)));
        assert!(spec.submit_on_enter);

        let inverted = TextAreaSpec::new("").auto_grow(6, 2);
        assert_eq!(inverted.auto_grow, Some((6, 6)));
    }

    #[test]
    fn floating_overlay_spec_defaults_and_clamps_margin() {
        let default_spec = FloatingOverlaySpec::at(42.0, 96.0);
        assert_eq!(default_spec.anchor, Anchor::TopLeft);
        assert_eq!(default_spec.origin, point(px(42.0), px(96.0)));
        assert_eq!(default_spec.window_margin, 8.0);
        assert_eq!(default_spec.priority, 2);

        let custom = default_spec
            .anchor(Anchor::BottomRight)
            .window_margin(-12.0)
            .priority(4);
        assert_eq!(custom.anchor, Anchor::BottomRight);
        assert_eq!(custom.window_margin, 0.0);
        assert_eq!(custom.priority, 4);
    }

    #[test]
    fn icon_helpers_construct_for_both_icon_name_enums_and_svg_paths() {
        let kit = icon(KitIconName::Plus, 12.0);
        let comp = colored_icon(ComponentIconName::Check, 14.0, crate::DARK.accent.to_hsla());
        let raw = svg_icon("icons/users.svg", 13.0, crate::DARK.fg.to_hsla());
        let _ = (kit, comp, raw);
    }

    #[test]
    fn overlay_and_chrome_builders_construct_without_window() {
        let overlay = floating_overlay(FloatingOverlaySpec::at(12.0, 24.0), div());
        let scrim = modal_scrim(&crate::DARK);
        let bar = title_bar_chrome(&crate::DARK, 38.0);
        let _ = (overlay, scrim, bar);
    }
}
