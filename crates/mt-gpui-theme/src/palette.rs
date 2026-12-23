//! Terminal ANSI palette, mirrored from `DARK_THEME` / `LIGHT_THEME` in
//! `src/renderer/term.ts` (which mirrors `style.css`).
//!
//! The ANSI colours are NOT the same set inverted: each light hue keeps its
//! identity and moves down the lightness axis until it clears AA on `#f2f2f4`,
//! and `white` / `brightWhite` are dark on a light canvas because a program
//! asking for "white text" is asking for contrast against its background.
//! `minimumContrastRatio` (see [`crate::color_scheme::minimum_contrast_for`])
//! is what pulls truecolor emissions that were picked for the dark canvas back
//! into legibility on the light one.

use crate::color::{Color, ColorScheme};

/// The 16 ANSI colors, indexed 0..=15 (normal 0..=7, bright 8..=15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnsiColor {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
}

impl AnsiColor {
    /// ANSI index 0..=15.
    pub const fn index(self) -> u8 {
        match self {
            Self::Black => 0,
            Self::Red => 1,
            Self::Green => 2,
            Self::Yellow => 3,
            Self::Blue => 4,
            Self::Magenta => 5,
            Self::Cyan => 6,
            Self::White => 7,
            Self::BrightBlack => 8,
            Self::BrightRed => 9,
            Self::BrightGreen => 10,
            Self::BrightYellow => 11,
            Self::BrightBlue => 12,
            Self::BrightMagenta => 13,
            Self::BrightCyan => 14,
            Self::BrightWhite => 15,
        }
    }
}

/// Complete xterm-style terminal theme for one color scheme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerminalPalette {
    pub scheme: ColorScheme,
    pub background: Color,
    pub foreground: Color,
    pub cursor: Color,
    pub cursor_accent: Color,
    pub selection_background: Color,
    pub black: Color,
    pub red: Color,
    pub green: Color,
    pub yellow: Color,
    pub blue: Color,
    pub magenta: Color,
    pub cyan: Color,
    pub white: Color,
    pub bright_black: Color,
    pub bright_red: Color,
    pub bright_green: Color,
    pub bright_yellow: Color,
    pub bright_blue: Color,
    pub bright_magenta: Color,
    pub bright_cyan: Color,
    pub bright_white: Color,
}

impl TerminalPalette {
    pub const fn dark() -> Self {
        Self {
            scheme: ColorScheme::Dark,
            background: Color::hex(0x101114),
            foreground: Color::hex(0xd4d4d8),
            cursor: Color::hex(0xdcdce0),
            cursor_accent: Color::hex(0x101114),
            selection_background: Color::hex(0x33384a),
            black: Color::hex(0x2a2a2e),
            red: Color::hex(0xe06c6c),
            green: Color::hex(0x6bbf73),
            yellow: Color::hex(0xd4a751),
            blue: Color::hex(0x7aa2f7),
            magenta: Color::hex(0xbb9af7),
            cyan: Color::hex(0x6fc4c9),
            white: Color::hex(0xc0c0c6),
            bright_black: Color::hex(0x5c5c64),
            bright_red: Color::hex(0xf07c7c),
            bright_green: Color::hex(0x82d489),
            bright_yellow: Color::hex(0xe6bd69),
            bright_blue: Color::hex(0x9ab8ff),
            bright_magenta: Color::hex(0xd0b4ff),
            bright_cyan: Color::hex(0x8ad8dd),
            bright_white: Color::hex(0xf2f2f5),
        }
    }

    pub const fn light() -> Self {
        Self {
            scheme: ColorScheme::Light,
            background: Color::hex(0xf2f2f4),
            foreground: Color::hex(0x2e2e33),
            cursor: Color::hex(0x2e2e33),
            cursor_accent: Color::hex(0xf2f2f4),
            selection_background: Color::hex(0xc9d5f2),
            black: Color::hex(0x2e2e33),
            red: Color::hex(0xb53a30),
            green: Color::hex(0x2a7a38),
            yellow: Color::hex(0x8a6410),
            blue: Color::hex(0x2f5fd0),
            magenta: Color::hex(0x8a3fa8),
            cyan: Color::hex(0x17727a),
            white: Color::hex(0x6b6b73),
            bright_black: Color::hex(0x676770),
            bright_red: Color::hex(0xcf3b2f),
            bright_green: Color::hex(0x2f8a3f),
            bright_yellow: Color::hex(0xa8770f),
            bright_blue: Color::hex(0x3b6fe0),
            bright_magenta: Color::hex(0x9c4fbb),
            bright_cyan: Color::hex(0x1a808a),
            bright_white: Color::hex(0x1c1c1f),
        }
    }

    pub const fn for_scheme(scheme: ColorScheme) -> Self {
        match scheme {
            ColorScheme::Dark => Self::dark(),
            ColorScheme::Light => Self::light(),
        }
    }

    pub const fn ansi(&self, color: AnsiColor) -> Color {
        match color {
            AnsiColor::Black => self.black,
            AnsiColor::Red => self.red,
            AnsiColor::Green => self.green,
            AnsiColor::Yellow => self.yellow,
            AnsiColor::Blue => self.blue,
            AnsiColor::Magenta => self.magenta,
            AnsiColor::Cyan => self.cyan,
            AnsiColor::White => self.white,
            AnsiColor::BrightBlack => self.bright_black,
            AnsiColor::BrightRed => self.bright_red,
            AnsiColor::BrightGreen => self.bright_green,
            AnsiColor::BrightYellow => self.bright_yellow,
            AnsiColor::BrightBlue => self.bright_blue,
            AnsiColor::BrightMagenta => self.bright_magenta,
            AnsiColor::BrightCyan => self.bright_cyan,
            AnsiColor::BrightWhite => self.bright_white,
        }
    }

    /// The 16 ANSI colours in index order 0..=15.
    pub const fn ansi16(&self) -> [Color; 16] {
        [
            self.black,
            self.red,
            self.green,
            self.yellow,
            self.blue,
            self.magenta,
            self.cyan,
            self.white,
            self.bright_black,
            self.bright_red,
            self.bright_green,
            self.bright_yellow,
            self.bright_blue,
            self.bright_magenta,
            self.bright_cyan,
            self.bright_white,
        ]
    }

    /// Colour at ANSI index 0..=15, if in range (for OSC 4 palette replies).
    pub const fn ansi_indexed(&self, index: u8) -> Option<Color> {
        if index >= 16 {
            return None;
        }
        Some(self.ansi16()[index as usize])
    }
}

pub const DARK: TerminalPalette = TerminalPalette::dark();
pub const LIGHT: TerminalPalette = TerminalPalette::light();

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_hex(actual: Color, expected: u32) {
        assert_eq!(actual.to_u32_rgb(), expected, "got {actual:?}");
    }

    #[test]
    fn dark_palette_matches_term_ts() {
        let p = TerminalPalette::dark();
        assert_hex(p.background, 0x101114);
        assert_hex(p.foreground, 0xd4d4d8);
        assert_hex(p.cursor, 0xdcdce0);
        assert_hex(p.cursor_accent, 0x101114);
        assert_hex(p.selection_background, 0x33384a);
        assert_hex(p.black, 0x2a2a2e);
        assert_hex(p.red, 0xe06c6c);
        assert_hex(p.green, 0x6bbf73);
        assert_hex(p.yellow, 0xd4a751);
        assert_hex(p.blue, 0x7aa2f7);
        assert_hex(p.magenta, 0xbb9af7);
        assert_hex(p.cyan, 0x6fc4c9);
        assert_hex(p.white, 0xc0c0c6);
        assert_hex(p.bright_black, 0x5c5c64);
        assert_hex(p.bright_red, 0xf07c7c);
        assert_hex(p.bright_green, 0x82d489);
        assert_hex(p.bright_yellow, 0xe6bd69);
        assert_hex(p.bright_blue, 0x9ab8ff);
        assert_hex(p.bright_magenta, 0xd0b4ff);
        assert_hex(p.bright_cyan, 0x8ad8dd);
        assert_hex(p.bright_white, 0xf2f2f5);
    }

    #[test]
    fn light_palette_matches_term_ts() {
        let p = TerminalPalette::light();
        assert_hex(p.background, 0xf2f2f4);
        assert_hex(p.foreground, 0x2e2e33);
        assert_hex(p.cursor, 0x2e2e33);
        assert_hex(p.cursor_accent, 0xf2f2f4);
        assert_hex(p.selection_background, 0xc9d5f2);
        assert_hex(p.black, 0x2e2e33);
        assert_hex(p.red, 0xb53a30);
        assert_hex(p.green, 0x2a7a38);
        assert_hex(p.yellow, 0x8a6410);
        assert_hex(p.blue, 0x2f5fd0);
        assert_hex(p.magenta, 0x8a3fa8);
        assert_hex(p.cyan, 0x17727a);
        assert_hex(p.white, 0x6b6b73);
        assert_hex(p.bright_black, 0x676770);
        assert_hex(p.bright_red, 0xcf3b2f);
        assert_hex(p.bright_green, 0x2f8a3f);
        assert_hex(p.bright_yellow, 0xa8770f);
        assert_hex(p.bright_blue, 0x3b6fe0);
        assert_hex(p.bright_magenta, 0x9c4fbb);
        assert_hex(p.bright_cyan, 0x1a808a);
        assert_hex(p.bright_white, 0x1c1c1f);
    }

    #[test]
    fn ansi_index_and_lookup_cover_all_sixteen_slots() {
        for p in [TerminalPalette::dark(), TerminalPalette::light()] {
            let all = p.ansi16();
            assert_eq!(all.len(), 16);
            for (i, color) in all.iter().enumerate() {
                assert_eq!(p.ansi_indexed(i as u8), Some(*color));
            }
            assert_eq!(p.ansi_indexed(16), None);
            assert_eq!(p.ansi(AnsiColor::Black), all[0]);
            assert_eq!(p.ansi(AnsiColor::White), all[7]);
            assert_eq!(p.ansi(AnsiColor::BrightBlack), all[8]);
            assert_eq!(p.ansi(AnsiColor::BrightWhite), all[15]);
            assert_eq!(AnsiColor::BrightWhite.index(), 15);
        }
    }

    #[test]
    fn light_white_is_dark_and_every_ansi_colour_is_legible_on_its_canvas() {
        let light = TerminalPalette::light();
        // A program asking for white text against a light canvas must get a
        // dark ink, not invisible white.
        assert!(light.white.relative_luminance() < light.background.relative_luminance());
        assert!(light.bright_white.relative_luminance() < light.background.relative_luminance());

        for p in [TerminalPalette::dark(), TerminalPalette::light()] {
            assert!(p.foreground.contrast_ratio(p.background) >= 4.5);
            for (i, color) in p.ansi16().into_iter().enumerate() {
                let ratio = color.contrast_ratio(p.background);
                // ANSI black/bright black on the dark canvas are deliberately
                // dark inks used for shading and reverse-video blocks, not
                // body text. Every other hue clears 3:1 — and so does every
                // light-theme slot, where "white" was remapped to dark ink.
                if p.scheme == ColorScheme::Dark && (i == 0 || i == 8) {
                    continue;
                }
                assert!(
                    ratio >= 3.0,
                    "{:?} ansi[{i}] {color:?} on background is {ratio:.2}:1",
                    p.scheme
                );
            }
        }
    }

    #[test]
    fn palette_for_scheme_matches_mode_constructors() {
        assert_eq!(
            TerminalPalette::for_scheme(ColorScheme::Dark),
            TerminalPalette::dark()
        );
        assert_eq!(
            TerminalPalette::for_scheme(ColorScheme::Light),
            TerminalPalette::light()
        );
        // Terminal background tracks the chrome canvas so a terminal never
        // reads as a pasted-in rectangle.
        assert_eq!(
            TerminalPalette::dark().background,
            crate::theme::GraphiteTheme::dark().canvas
        );
        assert_eq!(
            TerminalPalette::light().background,
            crate::theme::GraphiteTheme::light().canvas
        );
    }
}
