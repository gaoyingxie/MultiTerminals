//! Mapping from `alacritty_terminal` cell colours onto the Graphite palette.
//!
//! The 16 ANSI slots come from [`TerminalPalette`] (which mirrors `term.ts`);
//! default foreground/background come from [`GraphiteTheme`] (`term_fg` / `canvas`),
//! so a terminal's canvas always matches the chrome around it. The 256-colour
//! cube and 24-bit truecolor values are exact, because programs that ask for
//! them mean the literal RGB value.

use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::{Color as AnsiTermColor, NamedColor, Rgb};
use mt_gpui_theme::{Color, GraphiteTheme, TerminalPalette};

/// Resolved foreground/background for one cell, after inverse/dim handling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellColors {
    pub fg: Color,
    pub bg: Color,
}

/// Maps terminal colour values to Graphite `Color`s for one theme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TermColors {
    pub palette: TerminalPalette,
    pub theme: GraphiteTheme,
}

impl TermColors {
    pub fn new(theme: GraphiteTheme) -> Self {
        Self {
            palette: TerminalPalette::for_scheme(theme.scheme),
            theme,
        }
    }

    pub fn dark() -> Self {
        Self::new(GraphiteTheme::dark())
    }

    pub fn light() -> Self {
        Self::new(GraphiteTheme::light())
    }

    /// Default canvas: the chrome canvas, so the terminal doesn't read as a
    /// pasted-in rectangle (same reasoning as `TerminalPalette::background`).
    pub fn background(&self) -> Color {
        self.theme.canvas
    }

    /// Default text colour (`--term-fg`).
    pub fn foreground(&self) -> Color {
        self.theme.term_fg
    }

    pub fn cursor(&self) -> Color {
        self.palette.cursor
    }

    pub fn cursor_accent(&self) -> Color {
        self.palette.cursor_accent
    }

    pub fn selection_background(&self) -> Color {
        self.palette.selection_background
    }

    /// ANSI slot 0..=15 from the theme palette.
    pub fn ansi(&self, index: u8) -> Color {
        self.palette.ansi16()[(index & 0x0f) as usize]
    }

    /// xterm 256-colour index: 0..16 ANSI, 16..232 6×6×6 cube, 232..256 greys.
    pub fn indexed(&self, index: u8) -> Color {
        if index < 16 {
            return self.ansi(index);
        }
        if index < 232 {
            let i = index - 16;
            let r = i / 36;
            let g = (i % 36) / 6;
            let b = i % 6;
            let level = |c: u8| if c == 0 { 0 } else { 55 + c * 40 };
            return rgb_color(level(r), level(g), level(b));
        }
        let v = 8 + (index - 232) * 10;
        rgb_color(v, v, v)
    }

    pub fn named(&self, name: NamedColor) -> Color {
        match name {
            NamedColor::Black => self.palette.black,
            NamedColor::Red => self.palette.red,
            NamedColor::Green => self.palette.green,
            NamedColor::Yellow => self.palette.yellow,
            NamedColor::Blue => self.palette.blue,
            NamedColor::Magenta => self.palette.magenta,
            NamedColor::Cyan => self.palette.cyan,
            NamedColor::White => self.palette.white,
            NamedColor::BrightBlack => self.palette.bright_black,
            NamedColor::BrightRed => self.palette.bright_red,
            NamedColor::BrightGreen => self.palette.bright_green,
            NamedColor::BrightYellow => self.palette.bright_yellow,
            NamedColor::BrightBlue => self.palette.bright_blue,
            NamedColor::BrightMagenta => self.palette.bright_magenta,
            NamedColor::BrightCyan => self.palette.bright_cyan,
            NamedColor::BrightWhite => self.palette.bright_white,
            NamedColor::Foreground | NamedColor::BrightForeground => self.foreground(),
            NamedColor::Background => self.background(),
            NamedColor::Cursor => self.palette.cursor,
            NamedColor::DimForeground => blend(self.foreground(), self.background(), 0.45),
            NamedColor::DimBlack => blend(self.palette.black, self.background(), 0.4),
            NamedColor::DimRed => blend(self.palette.red, self.background(), 0.4),
            NamedColor::DimGreen => blend(self.palette.green, self.background(), 0.4),
            NamedColor::DimYellow => blend(self.palette.yellow, self.background(), 0.4),
            NamedColor::DimBlue => blend(self.palette.blue, self.background(), 0.4),
            NamedColor::DimMagenta => blend(self.palette.magenta, self.background(), 0.4),
            NamedColor::DimCyan => blend(self.palette.cyan, self.background(), 0.4),
            NamedColor::DimWhite => blend(self.palette.white, self.background(), 0.4),
        }
    }

    /// Resolve one colour value (fg or bg) without inversion.
    pub fn resolve(&self, color: AnsiTermColor) -> Color {
        match color {
            AnsiTermColor::Spec(rgb) => rgb_color(rgb.r, rgb.g, rgb.b),
            AnsiTermColor::Indexed(index) => self.indexed(index),
            AnsiTermColor::Named(name) => self.named(name),
        }
    }

    /// xterm's `drawBoldTextInBrightColors: true` (0.9.9 term.ts): bold named
    /// ANSI 0..=7 foregrounds promote to their bright counterparts. Explicit
    /// RGB/indexed colours and the default foreground are left alone.
    fn bold_promote(fg: AnsiTermColor, flags: Flags) -> AnsiTermColor {
        if !flags.contains(Flags::BOLD) {
            return fg;
        }
        match fg {
            AnsiTermColor::Named(name) => {
                let bright = match name {
                    NamedColor::Black => NamedColor::BrightBlack,
                    NamedColor::Red => NamedColor::BrightRed,
                    NamedColor::Green => NamedColor::BrightGreen,
                    NamedColor::Yellow => NamedColor::BrightYellow,
                    NamedColor::Blue => NamedColor::BrightBlue,
                    NamedColor::Magenta => NamedColor::BrightMagenta,
                    NamedColor::Cyan => NamedColor::BrightCyan,
                    NamedColor::White => NamedColor::BrightWhite,
                    other => other,
                };
                AnsiTermColor::Named(bright)
            }
            other => other,
        }
    }

    /// Resolve a pair of cell colours, applying bold-bright, DIM and INVERSE flags.
    pub fn resolve_cell(&self, fg: AnsiTermColor, bg: AnsiTermColor, flags: Flags) -> CellColors {
        let mut fg_color = self.resolve(Self::bold_promote(fg, flags));
        let mut bg_color = self.resolve(bg);
        if flags.contains(Flags::DIM) {
            fg_color = blend(fg_color, bg_color, 0.4);
        }
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg_color, &mut bg_color);
        }
        CellColors {
            fg: fg_color,
            bg: bg_color,
        }
    }

    /// Resolve a raw RGB pair (used by tests / OSC colour queries).
    pub fn from_rgb(rgb: Rgb) -> Color {
        rgb_color(rgb.r, rgb.g, rgb.b)
    }

    /// Resolve an alacritty colour index (OSC 4 / 10 / 11 / 12 queries):
    /// 0..=255 indexed, then `NamedColor` discriminants (256 = foreground,
    /// 257 = background, 258 = cursor, 259..=268 dim/bright variants).
    pub fn rgb_for_index(&self, index: usize) -> Option<Rgb> {
        let color = if index < 256 {
            self.indexed(index as u8)
        } else {
            let name = match index {
                256 => NamedColor::Foreground,
                257 => NamedColor::Background,
                258 => NamedColor::Cursor,
                259 => NamedColor::DimBlack,
                260 => NamedColor::DimRed,
                261 => NamedColor::DimGreen,
                262 => NamedColor::DimYellow,
                263 => NamedColor::DimBlue,
                264 => NamedColor::DimMagenta,
                265 => NamedColor::DimCyan,
                266 => NamedColor::DimWhite,
                267 => NamedColor::BrightForeground,
                268 => NamedColor::DimForeground,
                _ => return None,
            };
            self.named(name)
        };
        Some(Rgb {
            r: color.r,
            g: color.g,
            b: color.b,
        })
    }
}

fn rgb_color(r: u8, g: u8, b: u8) -> Color {
    Color::hex(((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
}

/// Linear blend `a -> b` by `t` (`0.0` = a, `1.0` = b).
fn blend(a: Color, b: Color, t: f32) -> Color {
    let mix = |x: u8, y: u8| -> u8 {
        let v = x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0);
        v.round().clamp(0.0, 255.0) as u8
    };
    Color::rgba(mix(a.r, b.r), mix(a.g, b.g), mix(a.b, b.b), a.a + (b.a - a.a) * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(c: Color) -> u32 {
        c.to_u32_rgb()
    }

    #[test]
    fn default_colors_come_from_graphite_theme() {
        let dark = TermColors::dark();
        assert_eq!(hex(dark.background()), 0x101114);
        assert_eq!(hex(dark.foreground()), 0xd4d4d8);
        assert_eq!(hex(dark.cursor()), 0xdcdce0);
        assert_eq!(hex(dark.cursor_accent()), 0x101114);
        assert_eq!(hex(dark.selection_background()), 0x33384a);

        let light = TermColors::light();
        assert_eq!(hex(light.background()), 0xf2f2f4);
        assert_eq!(hex(light.foreground()), 0x2e2e33);
    }

    #[test]
    fn ansix16_matches_palette() {
        let colors = TermColors::dark();
        let palette = colors.palette;
        let all = palette.ansi16();
        for i in 0..16u8 {
            assert_eq!(colors.ansi(i), all[i as usize], "slot {i}");
            assert_eq!(colors.indexed(i), all[i as usize], "indexed {i}");
        }
        assert_eq!(hex(colors.named(NamedColor::Red)), 0xe06c6c);
        assert_eq!(hex(colors.named(NamedColor::BrightBlue)), 0x9ab8ff);
    }

    #[test]
    fn indexed_256_cube_and_grayscale_are_exact() {
        let colors = TermColors::dark();
        // 16 is black in the cube, 196 is pure red, 21 pure blue.
        assert_eq!(hex(colors.indexed(16)), 0x000000);
        assert_eq!(hex(colors.indexed(196)), 0xff0000);
        assert_eq!(hex(colors.indexed(21)), 0x0000ff);
        // 231 is the top of the cube: white.
        assert_eq!(hex(colors.indexed(231)), 0xffffff);
        // 232..255 grayscale ramp: 8, 18, ... 238.
        assert_eq!(hex(colors.indexed(232)), 0x080808);
        assert_eq!(hex(colors.indexed(233)), 0x121212);
        assert_eq!(hex(colors.indexed(255)), 0xeeeeee);
    }

    #[test]
    fn truecolor_uses_literal_rgb() {
        let colors = TermColors::dark();
        let c = colors.resolve(AnsiTermColor::Spec(Rgb {
            r: 0x12,
            g: 0x34,
            b: 0x56,
        }));
        assert_eq!(hex(c), 0x123456);
        let cell = colors.resolve_cell(
            AnsiTermColor::Spec(Rgb {
                r: 255,
                g: 128,
                b: 0,
            }),
            AnsiTermColor::Spec(Rgb {
                r: 1,
                g: 2,
                b: 3,
            }),
            Flags::empty(),
        );
        assert_eq!(hex(cell.fg), 0xff8000);
        assert_eq!(hex(cell.bg), 0x010203);
    }

    #[test]
    fn inverse_swaps_default_and_explicit_colors() {
        let colors = TermColors::dark();
        let swapped_default =
            colors.resolve_cell(AnsiTermColor::Named(NamedColor::Foreground), AnsiTermColor::Named(NamedColor::Background), Flags::INVERSE);
        assert_eq!(hex(swapped_default.fg), 0x101114);
        assert_eq!(hex(swapped_default.bg), 0xd4d4d8);

        let swapped = colors.resolve_cell(
            AnsiTermColor::Named(NamedColor::Red),
            AnsiTermColor::Indexed(21),
            Flags::INVERSE,
        );
        assert_eq!(hex(swapped.fg), 0x0000ff);
        assert_eq!(hex(swapped.bg), 0xe06c6c);
    }

    #[test]
    fn dim_blends_foreground_toward_background() {
        let colors = TermColors::dark();
        let normal = colors.resolve_cell(
            AnsiTermColor::Spec(Rgb { r: 255, g: 255, b: 255 }),
            AnsiTermColor::Named(NamedColor::Background),
            Flags::empty(),
        );
        let dim = colors.resolve_cell(
            AnsiTermColor::Spec(Rgb { r: 255, g: 255, b: 255 }),
            AnsiTermColor::Named(NamedColor::Background),
            Flags::DIM,
        );
        assert_ne!(normal.fg, dim.fg);
        assert!(dim.fg.to_u32_rgb() < normal.fg.to_u32_rgb());
        assert_eq!(dim.bg, normal.bg);
    }

    #[test]
    fn bold_promotes_only_named_ansi_foregrounds() {
        let colors = TermColors::dark();
        let bold = colors.resolve_cell(
            AnsiTermColor::Named(NamedColor::Red),
            AnsiTermColor::Named(NamedColor::Background),
            Flags::BOLD,
        );
        assert_eq!(hex(bold.fg), hex(colors.named(NamedColor::BrightRed)));
        let plain = colors.resolve_cell(
            AnsiTermColor::Named(NamedColor::Red),
            AnsiTermColor::Named(NamedColor::Background),
            Flags::empty(),
        );
        assert_eq!(hex(plain.fg), hex(colors.named(NamedColor::Red)));
        // Explicit RGB and indexed colours are never rewritten by bold.
        let explicit = colors.resolve_cell(
            AnsiTermColor::Spec(Rgb { r: 1, g: 2, b: 3 }),
            AnsiTermColor::Named(NamedColor::Background),
            Flags::BOLD,
        );
        assert_eq!(hex(explicit.fg), 0x010203);
        let indexed = colors.resolve_cell(
            AnsiTermColor::Indexed(1),
            AnsiTermColor::Named(NamedColor::Background),
            Flags::BOLD,
        );
        assert_eq!(hex(indexed.fg), hex(colors.named(NamedColor::Red)));
        // Default foreground stays the theme foreground.
        let default = colors.resolve_cell(
            AnsiTermColor::Named(NamedColor::Foreground),
            AnsiTermColor::Named(NamedColor::Background),
            Flags::BOLD,
        );
        assert_eq!(hex(default.fg), hex(colors.foreground()));
        // Bold bright black promotes too.
        let bright_black = colors.resolve_cell(
            AnsiTermColor::Named(NamedColor::Black),
            AnsiTermColor::Named(NamedColor::Background),
            Flags::BOLD,
        );
        assert_eq!(hex(bright_black.fg), hex(colors.named(NamedColor::BrightBlack)));
    }

    #[test]
    fn rgb_for_index_maps_ansi_256_and_named_colors() {
        let colors = TermColors::dark();
        assert_eq!(
            colors.rgb_for_index(1),
            Some(Rgb { r: 0xe0, g: 0x6c, b: 0x6c })
        );
        assert_eq!(
            colors.rgb_for_index(196),
            Some(Rgb { r: 255, g: 0, b: 0 })
        );
        assert_eq!(
            colors.rgb_for_index(256),
            Some(Rgb { r: 0xd4, g: 0xd4, b: 0xd8 })
        );
        assert_eq!(
            colors.rgb_for_index(257),
            Some(Rgb { r: 0x10, g: 0x11, b: 0x14 })
        );
        assert_eq!(
            colors.rgb_for_index(258),
            Some(Rgb { r: 0xdc, g: 0xdc, b: 0xe0 })
        );
        assert_eq!(colors.rgb_for_index(999), None);
    }
}
