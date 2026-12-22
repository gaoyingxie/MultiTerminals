//! Graphite design tokens, translated from `src/renderer/style.css`.
//!
//! The rules the palette follows (see the header of `style.css`):
//!
//! 1. NO BOXES — a row earns a background only when hovered or selected.
//! 2. Borders are light translucent overlays (`rule`), not drawn rectangles.
//! 3. Colour carries meaning: Blue = focus/selection, Amber = uncommitted,
//!    Green = alive/clean, plus `danger` and the notification `done` gold.
//! 4. One type scale (10.5–13.5px, body 13.5px; dialogs 14/15px) and one
//!    radius pair (4px / 5px).
//!
//! Contrast budget: no text token falls below WCAG AA (4.5:1) on the surface
//! it is painted on, and body text stays under ~13:1.

use crate::color::{Color, ColorScheme};

/// The UI font stack's first family from `style.css` (`--font` is implicit on
/// `body`; GPUI takes one family per run, and the platform falls back).
pub const UI_FONT_FAMILY: &str = "Segoe UI Variable Text";

/// The first family of `--mono` in `style.css`.
pub const MONO_FONT_FAMILY: &str = "Cascadia Mono";

/// The terminal's default font size (`--chat-zoom` is derived from this same
/// setting, so one slider moves both surfaces). `settings.fontSize` overrides.
pub const DEFAULT_TERMINAL_FONT_SIZE: f32 = 14.5;

/// One layer of a CSS `box-shadow`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowLayer {
    pub x: f32,
    pub y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

impl ShadowLayer {
    pub const fn drop(x: f32, y: f32, blur: f32, color: Color) -> Self {
        Self {
            x,
            y,
            blur,
            spread: 0.0,
            color,
            inset: false,
        }
    }

    pub const fn ring(spread: f32, color: Color) -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            blur: 0.0,
            spread,
            color,
            inset: false,
        }
    }

    pub const fn inset(y: f32, blur: f32, color: Color) -> Self {
        Self {
            x: 0.0,
            y,
            blur,
            spread: 0.0,
            color,
            inset: true,
        }
    }
}

/// An ordered stack of shadow layers (CSS comma-separated shadow list).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    pub layers: &'static [ShadowLayer],
}

impl Shadow {
    /// Convert this Graphite shadow stack into GPUI [`gpui::BoxShadow`] layers
    /// for `.shadow(...)`.
    pub fn to_box_shadows(&self) -> Vec<gpui::BoxShadow> {
        self.layers
            .iter()
            .map(|layer| gpui::BoxShadow {
                color: layer.color.to_hsla(),
                offset: gpui::point(gpui::px(layer.x), gpui::px(layer.y)),
                blur_radius: gpui::px(layer.blur),
                spread_radius: gpui::px(layer.spread),
                inset: layer.inset,
            })
            .collect()
    }
}
/// The unified type scale. Rungs are the only sizes chrome text may use; the
/// dialog is the one deliberate exception (a modal is read, not scanned).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TypeScale {
    /// 10.5px — smallest captions / kbd hints.
    pub micro: f32,
    /// 11.5px — dense secondary labels.
    pub small: f32,
    /// 12px.
    pub base_sm: f32,
    /// 12.5px.
    pub base_md: f32,
    /// 13px.
    pub base_lg: f32,
    /// 13.5px — body text.
    pub body: f32,
    /// 14px — dialog body.
    pub dialog: f32,
    /// 15px — dialog question / title.
    pub dialog_title: f32,
}

pub const TYPE_SCALE: TypeScale = TypeScale {
    micro: 10.5,
    small: 11.5,
    base_sm: 12.0,
    base_md: 12.5,
    base_lg: 13.0,
    body: 13.5,
    dialog: 14.0,
    dialog_title: 15.0,
};

pub const RADIUS: f32 = 4.0;
pub const RADIUS_LG: f32 = 5.0;

/// Layout and motion metrics from the `:root` block of `style.css`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphiteMetrics {
    pub sidebar_width: f32,
    pub bar_h: f32,
    pub caption_reserve: f32,
    pub strip_w: f32,
    pub pad_x: f32,
    pub terminal_pad: f32,
    pub pane_head_h: f32,
    pub indent: f32,
    pub indent_step: f32,
    pub radius: f32,
    pub radius_lg: f32,
    /// One curve for the whole app: `cubic-bezier(0.16, 1, 0.3, 1)` — CSS
    /// coordinates (x1, y1, x2, y2); a GPUI-based consumer converts to a curve.
    pub ease_out: [f32; 4],
    pub dur_fast_ms: u32,
    pub dur_med_ms: u32,
    pub dur_slow_ms: u32,
}

pub const METRICS: GraphiteMetrics = GraphiteMetrics {
    sidebar_width: 258.0,
    bar_h: 38.0,
    caption_reserve: 138.0,
    strip_w: 70.0,
    pad_x: 10.0,
    terminal_pad: 12.0,
    pane_head_h: 38.0,
    indent: 28.0,
    indent_step: 12.0,
    radius: RADIUS,
    radius_lg: RADIUS_LG,
    ease_out: [0.16, 1.0, 0.3, 1.0],
    dur_fast_ms: 120,
    dur_med_ms: 200,
    dur_slow_ms: 320,
};

const fn layers<const N: usize>(list: &'static [ShadowLayer; N]) -> Shadow {
    Shadow { layers: list }
}

// Dark shadows: 45% black reads as depth on a near-black canvas.
const DARK_SHADOW: [ShadowLayer; 1] =
    [ShadowLayer::drop(0.0, 10.0, 26.0, Color::rgba(0, 0, 0, 0.45))];
const DARK_SHADOW_SM: [ShadowLayer; 1] =
    [ShadowLayer::drop(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0.45))];
/// Dark tabs earn depth from the `tab_active` surface step and its hairline
/// ring, never from a shadow.
const NO_SHADOW: Shadow = Shadow { layers: &[] };
const DARK_COMPOSE_SHADOW: [ShadowLayer; 3] = [
    ShadowLayer::drop(0.0, 1.0, 2.0, Color::rgba(0, 0, 0, 0.2)),
    ShadowLayer::drop(0.0, 4.0, 14.0, Color::rgba(0, 0, 0, 0.16)),
    ShadowLayer::inset(1.0, 0.0, Color::rgba(255, 255, 255, 0.04)),
];
const DARK_COMPOSE_SHADOW_FOCUS: [ShadowLayer; 2] = [
    ShadowLayer::drop(0.0, 1.0, 3.0, Color::rgba(0, 0, 0, 0.24)),
    ShadowLayer::drop(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0.2)),
];

// Light shadows are pulled well down rather than flipped: the same 45% black
// is depth on black and a smudge on near-white.
const LIGHT_SHADOW: [ShadowLayer; 1] =
    [ShadowLayer::drop(0.0, 10.0, 26.0, Color::rgba(0, 0, 0, 0.13))];
const LIGHT_SHADOW_SM: [ShadowLayer; 1] =
    [ShadowLayer::drop(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0.13))];
const LIGHT_TAB_ACTIVE_SHADOW: [ShadowLayer; 1] =
    [ShadowLayer::drop(0.0, 1.0, 3.0, Color::rgba(0, 0, 0, 0.07))];
const LIGHT_COMPOSE_SHADOW: [ShadowLayer; 2] = [
    ShadowLayer::drop(0.0, 1.0, 2.0, Color::rgba(0, 0, 0, 0.04)),
    ShadowLayer::drop(0.0, 4.0, 12.0, Color::rgba(0, 0, 0, 0.045)),
];
const LIGHT_COMPOSE_SHADOW_FOCUS: [ShadowLayer; 3] = [
    ShadowLayer::drop(0.0, 1.0, 3.0, Color::rgba(0, 0, 0, 0.05)),
    ShadowLayer::drop(0.0, 6.0, 16.0, Color::rgba(0, 0, 0, 0.06)),
    ShadowLayer::ring(3.0, Color::rgba(47, 95, 208, 0.08)),
];

/// Complete Graphite palette + metrics for one theme mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphiteTheme {
    pub scheme: ColorScheme,

    // ---- surfaces ---------------------------------------------------------
    pub canvas: Color,
    pub surface: Color,

    // ---- interaction: overlays so they sit on any surface -----------------
    pub row_hover: Color,
    pub row_active: Color,
    pub tab_active: Color,
    pub tab_active_ring: Color,
    pub tab_active_shadow: Shadow,
    pub session_active: Color,
    pub row_solid: Color,
    pub thumb: Color,
    pub thumb_hover: Color,

    // ---- borders ----------------------------------------------------------
    pub rule: Color,
    pub rule_strong: Color,
    /// The line between two panes — stronger than `rule` because two
    /// terminals paint the same canvas colour (1.4:1 against `--canvas`).
    pub divider: Color,

    // ---- depth ------------------------------------------------------------
    pub shadow: Shadow,
    pub shadow_sm: Shadow,
    pub compose_shadow: Shadow,
    pub compose_shadow_focus: Shadow,
    pub scrim: Color,

    // ---- text: three levels is enough -------------------------------------
    pub fg: Color,
    pub fg_dim: Color,
    pub fg_faint: Color,

    // ---- semantics --------------------------------------------------------
    pub accent: Color,
    pub ok: Color,
    pub warn: Color,
    pub danger: Color,
    pub done: Color,

    // ---- washes -----------------------------------------------------------
    pub accent_wash: Color,
    pub accent_wash_weak: Color,
    pub accent_wash_strong: Color,
    pub accent_ring: Color,
    pub accent_ring_strong: Color,
    pub danger_wash: Color,
    pub danger_ring: Color,

    // ---- brand marks (Claude/Pi/Git/PowerShell shared; Codex per-scheme) ----
    pub brand_claude: Color,
    pub brand_codex: Color,
    pub brand_git: Color,
    pub brand_pi: Color,
    pub brand_powershell: Color,

    // ---- terminal ---------------------------------------------------------
    pub term_fg: Color,

    // ---- scale / metrics --------------------------------------------------
    pub type_scale: TypeScale,
    pub metrics: GraphiteMetrics,
}

impl GraphiteTheme {
    pub const fn dark() -> Self {
        Self {
            scheme: ColorScheme::Dark,
            canvas: Color::hex(0x101114),
            surface: Color::hex(0x18191c),
            row_hover: Color::rgba(255, 255, 255, 0.038),
            row_active: Color::rgba(255, 255, 255, 0.068),
            tab_active: Color::hex(0x22242b),
            tab_active_ring: Color::rgba(255, 255, 255, 0.1),
            tab_active_shadow: NO_SHADOW,
            session_active: Color::hex(0x22242b),
            row_solid: Color::rgba(255, 255, 255, 0.1),
            thumb: Color::rgba(255, 255, 255, 0.09),
            thumb_hover: Color::rgba(255, 255, 255, 0.16),
            rule: Color::rgba(255, 255, 255, 0.1),
            rule_strong: Color::rgba(255, 255, 255, 0.1),
            divider: Color::rgba(255, 255, 255, 0.12),
            shadow: layers(&DARK_SHADOW),
            shadow_sm: layers(&DARK_SHADOW_SM),
            compose_shadow: layers(&DARK_COMPOSE_SHADOW),
            compose_shadow_focus: layers(&DARK_COMPOSE_SHADOW_FOCUS),
            scrim: Color::rgba(0, 0, 0, 0.38),
            fg: Color::hex(0xd6d6da),
            fg_dim: Color::hex(0xb5b8c2),
            fg_faint: Color::hex(0x9297a3),
            accent: Color::hex(0x86a9ed),
            ok: Color::hex(0x6bbf73),
            warn: Color::hex(0xd4a751),
            danger: Color::hex(0xe06c6c),
            done: Color::hex(0xe0a63c),
            accent_wash: Color::rgba(134, 169, 237, 0.08),
            accent_wash_weak: Color::rgba(134, 169, 237, 0.06),
            accent_wash_strong: Color::rgba(134, 169, 237, 0.1),
            accent_ring: Color::rgba(134, 169, 237, 0.4),
            accent_ring_strong: Color::rgba(134, 169, 237, 0.5),
            danger_wash: Color::rgba(224, 108, 108, 0.12),
            danger_ring: Color::rgba(224, 108, 108, 0.4),
            brand_claude: Color::hex(0xd97757),
            brand_codex: Color::hex(0x7a9dff),
            brand_git: Color::hex(0xf05032),
            brand_pi: Color::hex(0x4d9abf),
            brand_powershell: Color::hex(0x5391fe),
            term_fg: Color::hex(0xd4d4d8),
            type_scale: TYPE_SCALE,
            metrics: METRICS,
        }
    }

    pub const fn light() -> Self {
        Self {
            scheme: ColorScheme::Light,
            canvas: Color::hex(0xf2f2f4),
            surface: Color::hex(0xfafafa),
            row_hover: Color::rgba(0, 0, 0, 0.035),
            row_active: Color::rgba(0, 0, 0, 0.062),
            tab_active: Color::hex(0xffffff),
            tab_active_ring: Color::rgba(0, 0, 0, 0.09),
            tab_active_shadow: layers(&LIGHT_TAB_ACTIVE_SHADOW),
            // `--session-active: var(--row-active)` in the light block.
            session_active: Color::rgba(0, 0, 0, 0.062),
            row_solid: Color::rgba(0, 0, 0, 0.09),
            thumb: Color::rgba(0, 0, 0, 0.16),
            thumb_hover: Color::rgba(0, 0, 0, 0.28),
            rule: Color::rgba(0, 0, 0, 0.085),
            rule_strong: Color::rgba(0, 0, 0, 0.13),
            divider: Color::rgba(0, 0, 0, 0.2),
            shadow: layers(&LIGHT_SHADOW),
            shadow_sm: layers(&LIGHT_SHADOW_SM),
            compose_shadow: layers(&LIGHT_COMPOSE_SHADOW),
            compose_shadow_focus: layers(&LIGHT_COMPOSE_SHADOW_FOCUS),
            scrim: Color::rgba(0, 0, 0, 0.18),
            fg: Color::hex(0x2e2e33),
            fg_dim: Color::hex(0x4a4a52),
            fg_faint: Color::hex(0x676770),
            accent: Color::hex(0x2f5fd0),
            ok: Color::hex(0x2a7a38),
            warn: Color::hex(0x96660f),
            danger: Color::hex(0xc0392f),
            done: Color::hex(0x8a5a10),
            accent_wash: Color::rgba(47, 95, 208, 0.08),
            accent_wash_weak: Color::rgba(47, 95, 208, 0.06),
            accent_wash_strong: Color::rgba(47, 95, 208, 0.1),
            accent_ring: Color::rgba(47, 95, 208, 0.4),
            accent_ring_strong: Color::rgba(47, 95, 208, 0.55),
            danger_wash: Color::rgba(192, 57, 47, 0.1),
            danger_ring: Color::rgba(192, 57, 47, 0.4),
            brand_claude: Color::hex(0xd97757),
            brand_codex: Color::hex(0x4f5bff),
            brand_git: Color::hex(0xf05032),
            brand_pi: Color::hex(0x4d9abf),
            brand_powershell: Color::hex(0x5391fe),
            term_fg: Color::hex(0x2e2e33),
            type_scale: TYPE_SCALE,
            metrics: METRICS,
        }
    }

    pub const fn for_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Dark => Self::dark(),
            ColorScheme::Light => Self::light(),
        }
    }
}

pub const DARK: GraphiteTheme = GraphiteTheme::dark();
pub const LIGHT: GraphiteTheme = GraphiteTheme::light();

pub fn theme_for(scheme: ColorScheme) -> &'static GraphiteTheme {
    match scheme {
        ColorScheme::Dark => &DARK,
        ColorScheme::Light => &LIGHT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_color(c: Color, r: u8, g: u8, b: u8, a: f32) {
        assert_eq!((c.r, c.g, c.b), (r, g, b), "rgb mismatch: {c:?}");
        assert!((c.a - a).abs() < 1e-5, "alpha mismatch: {c:?} != {a}");
    }

    #[test]
    fn dark_surfaces_text_and_semantics_match_style_css() {
        let t = GraphiteTheme::dark();
        assert_color(t.canvas, 0x10, 0x11, 0x14, 1.0);
        assert_color(t.surface, 0x18, 0x19, 0x1c, 1.0);
        assert_color(t.fg, 0xd6, 0xd6, 0xda, 1.0);
        assert_color(t.fg_dim, 0xb5, 0xb8, 0xc2, 1.0);
        assert_color(t.fg_faint, 0x92, 0x97, 0xa3, 1.0);
        assert_color(t.accent, 0x86, 0xa9, 0xed, 1.0);
        assert_color(t.ok, 0x6b, 0xbf, 0x73, 1.0);
        assert_color(t.warn, 0xd4, 0xa7, 0x51, 1.0);
        assert_color(t.danger, 0xe0, 0x6c, 0x6c, 1.0);
        assert_color(t.done, 0xe0, 0xa6, 0x3c, 1.0);
        assert_color(t.term_fg, 0xd4, 0xd4, 0xd8, 1.0);
        assert_color(t.brand_claude, 0xd9, 0x77, 0x57, 1.0);
        assert_color(t.brand_codex, 0x7a, 0x9d, 0xff, 1.0);
        assert_color(t.brand_git, 0xf0, 0x50, 0x32, 1.0);
        assert_color(t.brand_pi, 0x4d, 0x9a, 0xbf, 1.0);
        assert_color(t.brand_powershell, 0x53, 0x91, 0xfe, 1.0);
    }

    #[test]
    fn dark_interaction_borders_and_washes_match_style_css() {
        let t = GraphiteTheme::dark();
        assert_color(t.row_hover, 255, 255, 255, 0.038);
        assert_color(t.row_active, 255, 255, 255, 0.068);
        assert_color(t.tab_active, 0x22, 0x24, 0x2b, 1.0);
        assert_color(t.tab_active_ring, 255, 255, 255, 0.1);
        assert_color(t.session_active, 0x22, 0x24, 0x2b, 1.0);
        assert_color(t.row_solid, 255, 255, 255, 0.1);
        assert_color(t.thumb, 255, 255, 255, 0.09);
        assert_color(t.thumb_hover, 255, 255, 255, 0.16);
        assert_color(t.rule, 255, 255, 255, 0.1);
        assert_color(t.rule_strong, 255, 255, 255, 0.1);
        assert_color(t.divider, 255, 255, 255, 0.12);
        assert_color(t.scrim, 0, 0, 0, 0.38);
        assert_color(t.accent_wash, 134, 169, 237, 0.08);
        assert_color(t.accent_wash_weak, 134, 169, 237, 0.06);
        assert_color(t.accent_wash_strong, 134, 169, 237, 0.1);
        assert_color(t.accent_ring, 134, 169, 237, 0.4);
        assert_color(t.accent_ring_strong, 134, 169, 237, 0.5);
        assert_color(t.danger_wash, 224, 108, 108, 0.12);
        assert_color(t.danger_ring, 224, 108, 108, 0.4);
    }

    #[test]
    fn light_surfaces_text_and_semantics_match_style_css() {
        let t = GraphiteTheme::light();
        assert_color(t.canvas, 0xf2, 0xf2, 0xf4, 1.0);
        assert_color(t.surface, 0xfa, 0xfa, 0xfa, 1.0);
        assert_color(t.fg, 0x2e, 0x2e, 0x33, 1.0);
        assert_color(t.fg_dim, 0x4a, 0x4a, 0x52, 1.0);
        assert_color(t.fg_faint, 0x67, 0x67, 0x70, 1.0);
        assert_color(t.accent, 0x2f, 0x5f, 0xd0, 1.0);
        assert_color(t.ok, 0x2a, 0x7a, 0x38, 1.0);
        assert_color(t.warn, 0x96, 0x66, 0x0f, 1.0);
        assert_color(t.danger, 0xc0, 0x39, 0x2f, 1.0);
        assert_color(t.done, 0x8a, 0x5a, 0x10, 1.0);
        assert_color(t.term_fg, 0x2e, 0x2e, 0x33, 1.0);
    }

    #[test]
    fn light_interaction_borders_and_washes_match_style_css() {
        let t = GraphiteTheme::light();
        assert_color(t.row_hover, 0, 0, 0, 0.035);
        assert_color(t.row_active, 0, 0, 0, 0.062);
        assert_color(t.tab_active, 255, 255, 255, 1.0);
        assert_color(t.tab_active_ring, 0, 0, 0, 0.09);
        assert_color(t.session_active, 0, 0, 0, 0.062);
        assert_color(t.row_solid, 0, 0, 0, 0.09);
        assert_color(t.thumb, 0, 0, 0, 0.16);
        assert_color(t.thumb_hover, 0, 0, 0, 0.28);
        assert_color(t.rule, 0, 0, 0, 0.085);
        assert_color(t.rule_strong, 0, 0, 0, 0.13);
        assert_color(t.divider, 0, 0, 0, 0.2);
        assert_color(t.scrim, 0, 0, 0, 0.18);
        assert_color(t.accent_wash, 47, 95, 208, 0.08);
        assert_color(t.accent_wash_weak, 47, 95, 208, 0.06);
        assert_color(t.accent_wash_strong, 47, 95, 208, 0.1);
        assert_color(t.accent_ring, 47, 95, 208, 0.4);
        assert_color(t.accent_ring_strong, 47, 95, 208, 0.55);
        assert_color(t.danger_wash, 192, 57, 47, 0.1);
        assert_color(t.danger_ring, 192, 57, 47, 0.4);
    }

    #[test]
    fn shadows_invert_depth_rather_than_flipping() {
        let dark = GraphiteTheme::dark();
        let light = GraphiteTheme::light();
        assert_eq!(dark.shadow.layers.len(), 1);
        assert_eq!(dark.shadow.layers[0].y, 10.0);
        assert_eq!(dark.shadow.layers[0].blur, 26.0);
        assert_color(dark.shadow.layers[0].color, 0, 0, 0, 0.45);
        assert_color(light.shadow.layers[0].color, 0, 0, 0, 0.13);
        assert_eq!(dark.shadow_sm.layers[0].blur, 18.0);
        assert_eq!(light.shadow_sm.layers[0].blur, 18.0);
        // Dark chrome carries no coloured glow: the focus stack is two neutral
        // drops, and a dark tab takes depth from its fill + hairline ring.
        assert_eq!(dark.compose_shadow_focus.layers.len(), 2);
        assert!(dark.compose_shadow_focus.layers.iter().all(|l| !l.inset));
        assert!(light.compose_shadow_focus.layers.iter().any(|l| l.spread == 3.0));
        assert_eq!(light.tab_active_shadow.layers[0].blur, 3.0);
        assert!(dark.tab_active_shadow.layers.is_empty());
        let gpui_shadows = dark.shadow.to_box_shadows();
        assert_eq!(gpui_shadows.len(), 1);
        assert!(!gpui_shadows[0].inset);
        assert_eq!(dark.compose_shadow_focus.to_box_shadows().len(), 2);
        assert!(dark.tab_active_shadow.to_box_shadows().is_empty());
    }

    #[test]
    fn type_scale_is_the_single_six_rung_ladder_plus_dialog() {
        let s = TYPE_SCALE;
        assert_eq!(s.micro, 10.5);
        assert_eq!(s.small, 11.5);
        assert_eq!(s.base_sm, 12.0);
        assert_eq!(s.base_md, 12.5);
        assert_eq!(s.base_lg, 13.0);
        assert_eq!(s.body, 13.5);
        assert_eq!(s.dialog, 14.0);
        assert_eq!(s.dialog_title, 15.0);
        // Dark and light share the same scale; only colour changes.
        assert_eq!(GraphiteTheme::dark().type_scale, s);
        assert_eq!(GraphiteTheme::light().type_scale, s);
    }

    #[test]
    fn radius_pair_is_4_and_5_px_in_both_themes() {
        assert_eq!(RADIUS, 4.0);
        assert_eq!(RADIUS_LG, 5.0);
        for t in [GraphiteTheme::dark(), GraphiteTheme::light()] {
            assert_eq!(t.metrics.radius, 4.0);
            assert_eq!(t.metrics.radius_lg, 5.0);
        }
    }

    #[test]
    fn metrics_match_style_css_root() {
        let m = METRICS;
        assert_eq!(m.sidebar_width, 258.0);
        assert_eq!(m.bar_h, 38.0);
        assert_eq!(m.caption_reserve, 138.0);
        assert_eq!(m.strip_w, 70.0);
        assert_eq!(m.pad_x, 10.0);
        assert_eq!(m.terminal_pad, 12.0);
        assert_eq!(m.pane_head_h, 38.0);
        assert_eq!(m.indent, 28.0);
        assert_eq!(m.indent_step, 12.0);
        assert_eq!(m.dur_fast_ms, 120);
        assert_eq!(m.dur_med_ms, 200);
        assert_eq!(m.dur_slow_ms, 320);
        assert_eq!(m.ease_out, [0.16, 1.0, 0.3, 1.0]);
        // The tab bar must be exactly as tall as the caption strip, otherwise
        // the OS buttons hang over the top-right terminal's first row.
        assert_eq!(m.pane_head_h, m.bar_h);
    }

    #[test]
    fn text_tokens_respect_the_contrast_budget() {
        for t in [GraphiteTheme::dark(), GraphiteTheme::light()] {
            let fg_on_canvas = t.fg.contrast_ratio(t.canvas);
            assert!(fg_on_canvas >= 4.5, "{:?} fg/canvas {fg_on_canvas}", t.scheme);
            assert!(fg_on_canvas <= 13.5, "{:?} fg/canvas {fg_on_canvas}", t.scheme);
            for (name, color) in [
                ("fg", t.fg),
                ("fg_dim", t.fg_dim),
                ("fg_faint", t.fg_faint),
                ("accent", t.accent),
                ("ok", t.ok),
                ("warn", t.warn),
                ("danger", t.danger),
                ("done", t.done),
            ] {
                let ratio = color.contrast_ratio(t.surface);
                assert!(
                    ratio >= 4.5,
                    "{:?} {name} on surface is {ratio:.2}:1, below AA",
                    t.scheme
                );
            }
        }
    }

    #[test]
    fn brand_marks_match_official_colors_in_both_themes() {
        let dark = GraphiteTheme::dark();
        let light = GraphiteTheme::light();
        assert_eq!(dark.brand_claude, light.brand_claude);
        assert_eq!(dark.brand_git, light.brand_git);
        assert_eq!(dark.brand_pi, light.brand_pi);
        assert_eq!(dark.brand_powershell, light.brand_powershell);
        assert_color(light.brand_codex, 0x4f, 0x5b, 0xff, 1.0);
        for t in [dark, light] {
            assert_ne!(t.brand_claude, t.brand_pi);
            assert_ne!(t.brand_codex, t.brand_pi);
            assert_ne!(t.brand_codex, t.brand_claude);
        }
    }

    #[test]
    fn light_text_ladder_matches_the_measured_ratios() {
        let t = GraphiteTheme::light();
        let fg_canvas = t.fg.contrast_ratio(t.canvas);
        let dim_surface = t.fg_dim.contrast_ratio(t.surface);
        let faint_surface = t.fg_faint.contrast_ratio(t.surface);
        assert!((fg_canvas - 12.1).abs() < 0.2, "fg/canvas {fg_canvas}");
        assert!((dim_surface - 8.4).abs() < 0.2, "fg_dim/surface {dim_surface}");
        assert!(
            (faint_surface - 5.4).abs() < 0.2,
            "fg_faint/surface {faint_surface}"
        );
    }
}
