//! Core color types shared by the Graphite design tokens and the terminal palette.

use gpui::{Hsla, Rgba};

/// Which Graphite palette is in force (`data-theme` in the old CSS).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorScheme {
    Dark,
    Light,
}

impl ColorScheme {
    pub const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// A straight (non-premultiplied) sRGB color with an alpha channel.
///
/// Tokens keep their own representation instead of `gpui::Hsla` so the values
/// can be compared and asserted against `style.css` / `term.ts` exactly (a
/// round trip through HSL is lossy at the byte level). Convert with
/// [`Color::to_hsla`] only at the GPUI boundary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: f32,
}

impl Color {
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0.0,
    };

    /// `#rrggbb`, fully opaque.
    pub const fn hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
            a: 1.0,
        }
    }

    /// `rgba(r, g, b, a)` using 0..=255 channels and 0.0..=1.0 alpha, matching
    /// how CSS writes the Graphite overlay tokens.
    pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    /// `0xRRGGBB` (alpha dropped).
    pub const fn to_u32_rgb(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    pub fn to_rgba(self) -> Rgba {
        Rgba {
            r: self.r as f32 / 255.0,
            g: self.g as f32 / 255.0,
            b: self.b as f32 / 255.0,
            a: self.a,
        }
    }

    pub fn to_hsla(self) -> Hsla {
        Hsla::from(self.to_rgba())
    }

    /// WCAG relative luminance of the RGB channels (alpha ignored; tokens
    /// measured against a surface are solid).
    pub fn relative_luminance(self) -> f32 {
        fn channel(v: u8) -> f32 {
            let c = v as f32 / 255.0;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    /// WCAG contrast ratio between two opaque colors, in `1.0..=21.0`.
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let a = self.relative_luminance();
        let b = other.relative_luminance();
        let (hi, lo) = if a >= b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_rgb_round_trip() {
        let c = Color::hex(0x86a9ed);
        assert_eq!((c.r, c.g, c.b, c.a), (0x86, 0xa9, 0xed, 1.0));
        assert_eq!(c.to_u32_rgb(), 0x86a9ed);
    }

    #[test]
    fn contrast_of_black_and_white_is_maximal() {
        let ratio = Color::hex(0x000000).contrast_ratio(Color::hex(0xffffff));
        assert!((ratio - 21.0).abs() < 0.01, "got {ratio}");
        assert!((Color::hex(0x101114).contrast_ratio(Color::hex(0x101114)) - 1.0).abs() < 1e-4);
    }
}
