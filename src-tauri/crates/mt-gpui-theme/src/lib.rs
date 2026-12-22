//! MultiTerminals' Graphite design system for the GPUI UI.
//!
//! Three layers:
//!
//! - [`GraphiteTheme`] — the exact Dark/Light tokens from `src/renderer/style.css`
//!   (surfaces, interaction overlays, borders, depth, text ladder, semantic
//!   colours, washes, brand marks), plus the type scale and metrics.
//! - [`TerminalPalette`] — the 16-colour ANSI palettes from `term.ts`, plus
//!   cursor / selection / canvas colours.
//! - [`color_scheme`] — the DEC mode 2031 report state machine and the
//!   per-theme minimum contrast floor (ported from `color-scheme.ts`).
//!
//! [`adapter`] maps all of it onto `gpui_component::Theme` / `ThemeColor`.
//!
//! ## Design rules (from `style.css`)
//!
//! 1. NO BOXES: a row earns a background only when hovered or selected.
//! 2. Borders are light translucent overlays (`rule`), not drawn rectangles.
//! 3. Colour carries meaning: Blue = focus/selection, Amber = uncommitted,
//!    Green = alive/clean. Nothing else is tinted.
//! 4. One type scale: 10.5 / 11.5 / 12 / 12.5 / 13 / 13.5px, body 13.5px;
//!    dialogs are the one exception at 14 / 15px. One radius pair: 4 / 5px.

pub mod adapter;
pub mod color;
pub mod color_scheme;
pub mod gpui_compat;
pub mod palette;
pub mod tab_chip;
pub mod theme;

pub use adapter::{apply_theme, to_gpui_theme, to_theme_colors};
pub use color::{Color, ColorScheme};
pub use color_scheme::{
    color_scheme_report, flush_chunk, minimum_contrast_for, observe_theme, record_toggle,
    ColorSchemeState, ModeParam, DARK_MIN_CONTRAST, INITIAL_COLOR_SCHEME_STATE,
    LIGHT_MIN_CONTRAST, MODE_2031,
};
pub use palette::{AnsiColor, TerminalPalette};
pub use tab_chip::{
    titlebar_press_guard, TabChip,
    tab_chip, tab_chip_action_button, tab_chip_close_button, tab_chip_icon, tab_chip_label,
    tab_chip_menu_button, tab_chip_new_button, tab_chip_status_dot, tab_chip_tag, tab_strip,
    TAB_CHIP_ACTION_SIZE, TAB_CHIP_HEIGHT, TAB_CHIP_ICON_SIZE, TAB_CHIP_MAX_WIDTH,
    TAB_CHIP_NEW_SIZE,
};
pub use theme::{
    GraphiteMetrics, GraphiteTheme, Shadow, ShadowLayer, TypeScale, DEFAULT_TERMINAL_FONT_SIZE,
    DARK, LIGHT, METRICS, MONO_FONT_FAMILY, RADIUS, RADIUS_LG, TYPE_SCALE, UI_FONT_FAMILY,
};
