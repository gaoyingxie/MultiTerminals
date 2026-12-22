//! Adapter from [`GraphiteTheme`] to `gpui_component::Theme` / `ThemeColor`.
//!
//! Field names and types were checked against the real `gpui-component 1.0.0`
//! source (`src/theme/theme_color.rs`, `src/theme/mod.rs`):
//!
//! - `ThemeColor` is `#[non_exhaustive]`, so it is built from `Default::default()`
//!   and then assigned field by field.
//! - `Theme` is also `#[non_exhaustive]`, so it is built from `Theme::default()`
//!   and filled in, rather than a struct literal.
//! - The theme holds colors twice (`colors: ThemeColor` and `tokens: ThemeTokens`);
//!   `ThemeTokens::from(&colors)` keeps them in step.

use gpui::px;
use gpui_component::{Theme, ThemeColor, ThemeMode, ThemeTokens};

use crate::color::{Color, ColorScheme};
use crate::palette::TerminalPalette;
use crate::theme::{GraphiteTheme, MONO_FONT_FAMILY, UI_FONT_FAMILY};

impl From<ColorScheme> for ThemeMode {
    fn from(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Dark => ThemeMode::Dark,
            ColorScheme::Light => ThemeMode::Light,
        }
    }
}

/// The colour a foreground needs on top of a filled semantic button.
///
/// Dark inks over the light-ish dark-theme accents (`#86a9ed`, `#6bbf73`, …)
/// clear the contrast budget; light-theme accents are dark enough to carry
/// white text.
fn on_accent(scheme: ColorScheme) -> Color {
    match scheme {
        ColorScheme::Dark => Color::hex(0x101114),
        ColorScheme::Light => Color::hex(0xffffff),
    }
}

/// Translate a Graphite palette into `gpui_component`'s `ThemeColor`.
///
/// Token mapping:
/// - `background` = `canvas` (the terminal canvas), `sidebar` = `surface`
/// - `accent` / `ring` / `link` = semantic `accent` (Blue = focus/selection)
/// - `border` / `input` = `rule` / `rule_strong` (translucent edges, no boxes)
/// - `list_hover` / `table_hover` = `row_hover`, active rows = `row_active`
/// - danger/success/warning/info + their button/active/hover variants
/// - scrollbar thumbs come from `thumb` / `thumb_hover`
/// - `red`..`cyan_light` come from the terminal ANSI palette, so charts and
///   terminal share one set of hues
pub fn to_theme_colors(theme: &GraphiteTheme) -> ThemeColor {
    let palette = TerminalPalette::for_scheme(theme.scheme);
    let ink = on_accent(theme.scheme);
    let accent_hover = theme.accent.with_alpha(0.9);
    let accent_active = theme.accent.with_alpha(0.82);
    let danger_hover = theme.danger.with_alpha(0.9);
    let danger_active = theme.danger.with_alpha(0.82);
    let ok_hover = theme.ok.with_alpha(0.9);
    let ok_active = theme.ok.with_alpha(0.82);
    let warn_hover = theme.warn.with_alpha(0.9);
    let warn_active = theme.warn.with_alpha(0.82);

    // `#[non_exhaustive]` on the real type: start from Default, assign every
    // field. (No `..Default::default()` struct-update allowed either.)
    let mut c = ThemeColor::default();

    // gpui-component follows shadcn naming: `accent` is a subtle neutral
    // highlight/inline-code surface, while `primary` carries the brand blue.
    c.accent = theme.row_active.to_hsla();
    c.accent_foreground = theme.fg.to_hsla();
    c.accordion = theme.surface.to_hsla();
    c.background = theme.canvas.to_hsla();
    c.border = theme.rule.to_hsla();

    // Plain (secondary) button: resting surface is the row-active wash, hover
    // steps up to row-solid — style.css's note on `--row-solid`.
    c.button = theme.surface.to_hsla();
    c.button_hover = theme.row_hover.to_hsla();
    c.button_active = theme.row_active.to_hsla();
    c.button_foreground = theme.fg.to_hsla();

    c.button_danger = theme.danger.to_hsla();
    c.button_danger_hover = danger_hover.to_hsla();
    c.button_danger_active = danger_active.to_hsla();
    c.button_danger_foreground = ink.to_hsla();

    c.button_info = theme.accent.to_hsla();
    c.button_info_hover = accent_hover.to_hsla();
    c.button_info_active = accent_active.to_hsla();
    c.button_info_foreground = ink.to_hsla();

    c.button_primary = theme.accent.to_hsla();
    c.button_primary_hover = accent_hover.to_hsla();
    c.button_primary_active = accent_active.to_hsla();
    c.button_primary_foreground = ink.to_hsla();

    c.button_secondary = theme.surface.to_hsla();
    c.button_secondary_hover = theme.row_hover.to_hsla();
    c.button_secondary_active = theme.row_active.to_hsla();
    c.button_secondary_foreground = theme.fg_dim.to_hsla();

    c.button_success = theme.ok.to_hsla();
    c.button_success_hover = ok_hover.to_hsla();
    c.button_success_active = ok_active.to_hsla();
    c.button_success_foreground = ink.to_hsla();

    c.button_warning = theme.warn.to_hsla();
    c.button_warning_hover = warn_hover.to_hsla();
    c.button_warning_active = warn_active.to_hsla();
    c.button_warning_foreground = ink.to_hsla();

    c.group_box = theme.surface.to_hsla();
    c.group_box_foreground = theme.fg_dim.to_hsla();
    c.caret = theme.fg.to_hsla();

    c.chart_1 = theme.accent.to_hsla();
    c.chart_2 = theme.ok.to_hsla();
    c.chart_3 = theme.warn.to_hsla();
    c.chart_4 = palette.magenta.to_hsla();
    c.chart_5 = palette.cyan.to_hsla();
    c.chart_bullish = theme.ok.to_hsla();
    c.chart_bearish = theme.danger.to_hsla();
    c.chart_grid = theme.rule.to_hsla();

    c.danger = theme.danger.to_hsla();
    c.danger_hover = danger_hover.to_hsla();
    c.danger_active = danger_active.to_hsla();
    c.danger_foreground = ink.to_hsla();

    c.description_list_label = theme.surface.to_hsla();
    c.description_list_label_foreground = theme.fg_dim.to_hsla();
    c.drag_border = theme.accent.to_hsla();
    c.drop_target = theme.accent_wash.to_hsla();

    c.foreground = theme.fg.to_hsla();

    c.info = theme.accent.to_hsla();
    c.info_hover = accent_hover.to_hsla();
    c.info_active = accent_active.to_hsla();
    c.info_foreground = ink.to_hsla();

    // In gpui-component `input` is the INPUT BORDER color (the background is
    // derived: transparent mix in dark, background in light).
    c.input = theme.rule_strong.to_hsla();

    c.link = theme.accent.to_hsla();
    c.link_hover = theme.accent.to_hsla();
    c.link_active = theme.accent.to_hsla();

    c.list = theme.surface.to_hsla();
    c.list_hover = theme.row_hover.to_hsla();
    c.list_active = theme.row_active.to_hsla();
    c.list_active_border = theme.accent.to_hsla();
    c.list_even = theme.surface.to_hsla();
    c.list_head = theme.surface.to_hsla();
    c.list_highlight_foreground = theme.accent.to_hsla();

    c.muted = theme.surface.to_hsla();
    c.muted_foreground = theme.fg_faint.to_hsla();

    c.popover = theme.surface.to_hsla();
    c.popover_foreground = theme.fg.to_hsla();

    c.primary = theme.accent.to_hsla();
    c.primary_hover = accent_hover.to_hsla();
    c.primary_active = accent_active.to_hsla();
    c.primary_foreground = ink.to_hsla();

    c.progress_bar = theme.row_active.to_hsla();
    c.ring = theme.accent.to_hsla();

    // Thumb is a control rather than an edge; the track stays transparent so a
    // scrollbar never draws a column of chrome.
    c.scrollbar = Color::TRANSPARENT.to_hsla();
    c.scrollbar_thumb = theme.thumb.to_hsla();
    c.scrollbar_thumb_hover = theme.thumb_hover.to_hsla();

    c.secondary = theme.surface.to_hsla();
    c.secondary_hover = theme.row_hover.to_hsla();
    c.secondary_active = theme.row_active.to_hsla();
    c.secondary_foreground = theme.fg_dim.to_hsla();

    // Text selection mirrors the terminal's selection fill.
    c.selection = palette.selection_background.to_hsla();

    c.sidebar = theme.surface.to_hsla();
    c.sidebar_accent = theme.session_active.to_hsla();
    c.sidebar_accent_foreground = theme.fg.to_hsla();
    c.sidebar_border = theme.rule.to_hsla();
    c.sidebar_foreground = theme.fg.to_hsla();
    c.sidebar_primary = theme.accent.to_hsla();
    c.sidebar_primary_foreground = ink.to_hsla();

    c.skeleton = theme.row_hover.to_hsla();
    c.slider_bar = theme.row_active.to_hsla();
    c.slider_thumb = theme.accent.to_hsla();

    c.success = theme.ok.to_hsla();
    c.success_hover = ok_hover.to_hsla();
    c.success_active = ok_active.to_hsla();
    c.success_foreground = ink.to_hsla();

    c.switch = theme.row_active.to_hsla();
    c.switch_thumb = theme.fg.to_hsla();

    c.tab = theme.canvas.to_hsla();
    c.tab_active = theme.tab_active.to_hsla();
    c.tab_active_foreground = theme.fg.to_hsla();
    c.tab_bar = theme.canvas.to_hsla();
    c.tab_bar_segmented = theme.surface.to_hsla();
    c.tab_foreground = theme.fg_dim.to_hsla();

    c.table = theme.surface.to_hsla();
    c.table_hover = theme.row_hover.to_hsla();
    c.table_active = theme.row_active.to_hsla();
    c.table_active_border = theme.accent.to_hsla();
    c.table_even = theme.surface.to_hsla();
    c.table_head = theme.surface.to_hsla();
    c.table_head_foreground = theme.fg_dim.to_hsla();
    c.table_foot = theme.surface.to_hsla();
    c.table_foot_foreground = theme.fg_dim.to_hsla();
    c.table_row_border = theme.rule.to_hsla();

    c.title_bar = theme.surface.to_hsla();
    c.title_bar_border = theme.rule.to_hsla();
    c.status_bar = theme.surface.to_hsla();
    c.status_bar_border = theme.rule.to_hsla();

    c.warning = theme.warn.to_hsla();
    c.warning_hover = warn_hover.to_hsla();
    c.warning_active = warn_active.to_hsla();
    c.warning_foreground = ink.to_hsla();

    c.overlay = theme.scrim.to_hsla();
    c.window_border = theme.rule_strong.to_hsla();

    // Base ANSI hues, from the terminal palette (term.ts mirrors style.css).
    c.red = palette.red.to_hsla();
    c.red_light = palette.bright_red.to_hsla();
    c.green = palette.green.to_hsla();
    c.green_light = palette.bright_green.to_hsla();
    c.blue = palette.blue.to_hsla();
    c.blue_light = palette.bright_blue.to_hsla();
    c.yellow = palette.yellow.to_hsla();
    c.yellow_light = palette.bright_yellow.to_hsla();
    c.magenta = palette.magenta.to_hsla();
    c.magenta_light = palette.bright_magenta.to_hsla();
    c.cyan = palette.cyan.to_hsla();
    c.cyan_light = palette.bright_cyan.to_hsla();

    c
}

/// Build a complete `gpui_component::Theme` from Graphite.
///
/// Pure: no `App` is required, so it is unit-testable without a GPUI context.
/// To install it into a running app use [`apply_theme`].
pub fn to_gpui_theme(theme: &GraphiteTheme) -> Theme {
    let colors = to_theme_colors(theme);
    let mut out = Theme::default();
    out.mode = theme.scheme.into();
    out.colors = colors;
    out.tokens = ThemeTokens::from(&colors);
    out.font_family = UI_FONT_FAMILY.into();
    out.mono_font_family = MONO_FONT_FAMILY.into();
    out.font_size = px(theme.type_scale.body);
    out.mono_font_size = px(theme.type_scale.body);
    out.radius = px(theme.metrics.radius);
    out.radius_lg = px(theme.metrics.radius_lg);
    out.window_radius = px(0.0);
    out
}

/// Install Graphite as the global `gpui_component::Theme`.
///
/// Mode is switched in its own `Theme::change` first: per gpui-component's
/// `Theme::update` docs, setting `mode` inside an update reloads that mode's
/// registered config and replaces any colours/radii edited in the same closure.
pub fn apply_theme(cx: &mut gpui::App, theme: &GraphiteTheme) {
    let next = to_gpui_theme(theme);
    Theme::change(next.mode, None, cx);
    Theme::update(cx, |current| {
        current.colors = next.colors;
        current.tokens = next.tokens;
        current.font_family = next.font_family;
        current.mono_font_family = next.mono_font_family;
        current.font_size = next.font_size;
        current.mono_font_size = next.mono_font_size;
        current.radius = next.radius;
        current.radius_lg = next.radius_lg;
        current.window_radius = next.window_radius;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{DARK, LIGHT, RADIUS, RADIUS_LG, TYPE_SCALE};
    use gpui::Hsla;
    use gpui_component::ThemeMode;

    fn assert_hsla(actual: Hsla, expected: Color) {
        let expected = expected.to_hsla();
        assert!(
            (actual.h - expected.h).abs() < 1e-4
                && (actual.s - expected.s).abs() < 1e-4
                && (actual.l - expected.l).abs() < 1e-4
                && (actual.a - expected.a).abs() < 1e-4,
            "expected {expected:?}, got {actual:?}"
        );
    }

    #[test]
    fn dark_theme_maps_surfaces_text_and_semantics() {
        let colors = to_theme_colors(&GraphiteTheme::dark());
        assert_hsla(colors.background, DARK.canvas);
        assert_hsla(colors.sidebar, DARK.surface);
        assert_hsla(colors.sidebar_foreground, DARK.fg);
        assert_hsla(colors.foreground, DARK.fg);
        assert_hsla(colors.muted_foreground, DARK.fg_faint);
        assert_hsla(colors.border, DARK.rule);
        assert_hsla(colors.input, DARK.rule_strong);
        assert_hsla(colors.accent, DARK.row_active);
        assert_hsla(colors.accent_foreground, DARK.fg);
        assert_hsla(colors.ring, DARK.accent);
        assert_hsla(colors.danger, DARK.danger);
        assert_hsla(colors.success, DARK.ok);
        assert_hsla(colors.warning, DARK.warn);
        assert_hsla(colors.overlay, DARK.scrim);
    }

    #[test]
    fn light_theme_maps_surfaces_text_and_semantics() {
        let colors = to_theme_colors(&GraphiteTheme::light());
        assert_hsla(colors.background, LIGHT.canvas);
        assert_hsla(colors.sidebar, LIGHT.surface);
        assert_hsla(colors.foreground, LIGHT.fg);
        assert_hsla(colors.border, LIGHT.rule);
        assert_hsla(colors.accent, LIGHT.row_active);
        assert_hsla(colors.accent_foreground, LIGHT.fg);
        assert_hsla(colors.success, LIGHT.ok);
        assert_hsla(colors.warning, LIGHT.warn);
        assert_hsla(colors.danger, LIGHT.danger);
        assert_hsla(colors.overlay, LIGHT.scrim);
    }

    #[test]
    fn interaction_states_and_scrollbar_thumbs_keep_their_alpha() {
        for (theme, colors) in [
            (GraphiteTheme::dark(), to_theme_colors(&GraphiteTheme::dark())),
            (
                GraphiteTheme::light(),
                to_theme_colors(&GraphiteTheme::light()),
            ),
        ] {
            assert_hsla(colors.list_hover, theme.row_hover);
            assert_hsla(colors.list_active, theme.row_active);
            assert_hsla(colors.table_hover, theme.row_hover);
            assert_hsla(colors.table_active, theme.row_active);
            assert_hsla(colors.button_hover, theme.row_hover);
            assert_hsla(colors.button_active, theme.row_active);
            assert_hsla(colors.sidebar_accent, theme.session_active);
            assert_hsla(colors.tab_active, theme.tab_active);
            assert_hsla(colors.tab_foreground, theme.fg_dim);
            assert_hsla(colors.scrollbar_thumb, theme.thumb);
            assert_hsla(colors.scrollbar_thumb_hover, theme.thumb_hover);
            assert_eq!(colors.scrollbar.a, 0.0);
            // The Graphite overlay alphas survive the Hsla conversion.
            let ratio_ok = (colors.list_hover.a - theme.row_hover.a).abs() < 1e-4;
            assert!(ratio_ok, "alpha drifted: {:?}", colors.list_hover);
        }
    }

    #[test]
    fn primary_foreground_has_contrast_in_both_themes() {
        for (theme, colors) in [
            (GraphiteTheme::dark(), to_theme_colors(&GraphiteTheme::dark())),
            (
                GraphiteTheme::light(),
                to_theme_colors(&GraphiteTheme::light()),
            ),
        ] {
            // Round-trip the Hsla colors back to Color for a WCAG check.
            fn back(h: Hsla) -> Color {
                let rgba: gpui::Rgba = h.into();
                Color::rgba(
                    (rgba.r * 255.0).round() as u8,
                    (rgba.g * 255.0).round() as u8,
                    (rgba.b * 255.0).round() as u8,
                    rgba.a,
                )
            }
            let ratio = back(colors.primary_foreground).contrast_ratio(back(colors.primary));
            assert!(
                ratio >= 4.5,
                "{:?} primary_foreground/primary = {ratio:.2}",
                theme.scheme
            );
        }
    }

    #[test]
    fn to_gpui_theme_sets_mode_scale_radius_and_fonts() {
        let dark = to_gpui_theme(&DARK);
        assert_eq!(dark.mode, ThemeMode::Dark);
        assert_eq!(dark.font_size, px(TYPE_SCALE.body));
        assert_eq!(dark.mono_font_size, px(TYPE_SCALE.body));
        assert_eq!(dark.font_family.as_ref(), "Segoe UI Variable Text");
        assert_eq!(dark.mono_font_family.as_ref(), "Cascadia Mono");
        assert_eq!(dark.radius, px(RADIUS));
        assert_eq!(dark.radius_lg, px(RADIUS_LG));
        assert_eq!(dark.window_radius, px(0.0));

        let light = to_gpui_theme(&LIGHT);
        assert_eq!(light.mode, ThemeMode::Light);
        assert_eq!(light.radius, px(4.0));
        assert_eq!(light.radius_lg, px(5.0));
        assert_eq!(light.font_size, px(13.5));
    }

    #[test]
    fn tokens_and_colors_stay_in_step() {
        let dark = to_gpui_theme(&DARK);
        assert_hsla(dark.tokens.background.color, DARK.canvas);
        assert_hsla(dark.tokens.foreground.color, DARK.fg);
        assert_hsla(dark.tokens.border.color, DARK.rule);
        assert_hsla(dark.tokens.accent.color, DARK.row_active);
        assert_hsla(dark.tokens.sidebar.color, DARK.surface);
        assert_eq!(dark.tokens.background.color, dark.colors.background);
        assert_eq!(dark.tokens.list_hover.color, dark.colors.list_hover);
    }

    #[test]
    fn theme_mode_conversion_matches_scheme() {
        assert_eq!(ThemeMode::from(ColorScheme::Dark), ThemeMode::Dark);
        assert_eq!(ThemeMode::from(ColorScheme::Light), ThemeMode::Light);
    }
}
