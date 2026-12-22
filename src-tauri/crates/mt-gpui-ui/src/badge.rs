//! Semantic tones, status dots, pill badges, count badges and keycap hints.

use gpui::prelude::*;
use gpui::{div, px, App, FontWeight, Hsla, IntoElement, RenderOnce, SharedString, Window};
use mt_gpui_theme::gpui_compat::Icon;
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};

/// Semantic colour tone shared by badges, callouts, dots and chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tone {
    Neutral,
    Accent,
    Ok,
    Warn,
    Danger,
}

/// Resolved translucent wash, border and foreground for a [`Tone`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TonePalette {
    pub bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
}

/// Resolve a semantic [`Tone`] against a [`GraphiteTheme`].
pub fn tone_palette(theme: &GraphiteTheme, tone: Tone) -> TonePalette {
    match tone {
        Tone::Neutral => TonePalette {
            bg: theme.row_hover.to_hsla(),
            border: theme.rule.to_hsla(),
            fg: theme.fg_dim.to_hsla(),
        },
        Tone::Accent => TonePalette {
            bg: theme.accent_wash.to_hsla(),
            border: theme.accent_ring.to_hsla(),
            fg: theme.accent.to_hsla(),
        },
        Tone::Ok => {
            let fg = theme.ok.to_hsla();
            TonePalette {
                bg: fg.opacity(0.14),
                border: fg.opacity(0.36),
                fg,
            }
        }
        Tone::Warn => {
            let fg = theme.warn.to_hsla();
            TonePalette {
                bg: fg.opacity(0.14),
                border: fg.opacity(0.38),
                fg,
            }
        }
        Tone::Danger => TonePalette {
            bg: theme.danger_wash.to_hsla(),
            border: theme.danger_ring.to_hsla(),
            fg: theme.danger.to_hsla(),
        },
    }
}

/// Canonical tone mapping for worker / run / task status strings so sidebars,
/// cards and thread tabs never drift.
pub fn status_dot_tone(status: Option<&str>) -> Option<Tone> {
    match status.map(str::trim) {
        Some("running" | "in_progress") => Some(Tone::Accent),
        Some("waiting_answer" | "waiting" | "waiting_approval" | "waiting_gate" | "paused") => {
            Some(Tone::Warn)
        }
        Some("completed" | "done" | "ok" | "active" | "passed") => Some(Tone::Ok),
        Some("failed" | "error") => Some(Tone::Danger),
        Some("cancelled" | "canceled" | "interrupted" | "stopped" | "idle") => Some(Tone::Neutral),
        _ => None,
    }
}

/// Resolve the dot colour for a status string in the given theme.
pub fn status_dot_color(theme: &GraphiteTheme, status: Option<&str>) -> Option<Hsla> {
    let tone = status_dot_tone(status)?;
    let color = match tone {
        Tone::Neutral => theme.fg_faint.to_hsla(),
        Tone::Accent => theme.accent.to_hsla(),
        Tone::Ok => theme.ok.to_hsla(),
        Tone::Warn => theme.warn.to_hsla(),
        Tone::Danger => theme.danger.to_hsla(),
    };
    Some(color)
}

/// Small circular status indicator (default 6px).
#[derive(Clone, Copy, IntoElement)]
pub struct StatusDot {
    color: Hsla,
    size: f32,
}

impl StatusDot {
    pub fn new(color: Hsla) -> Self {
        Self { color, size: 6.0 }
    }

    pub fn tone(theme: &GraphiteTheme, tone: Tone) -> Self {
        let color = match tone {
            Tone::Neutral => theme.fg_faint.to_hsla(),
            Tone::Accent => theme.accent.to_hsla(),
            Tone::Ok => theme.ok.to_hsla(),
            Tone::Warn => theme.warn.to_hsla(),
            Tone::Danger => theme.danger.to_hsla(),
        };
        Self::new(color)
    }

    pub fn size(mut self, size_px: f32) -> Self {
        self.size = size_px.max(3.0);
        self
    }
}

impl RenderOnce for StatusDot {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .flex_none()
            .size(px(self.size))
            .rounded_full()
            .bg(self.color)
    }
}

/// Compact semantic status pill (3px radius, translucent wash + border).
#[derive(IntoElement)]
pub struct PillBadge {
    theme: GraphiteTheme,
    text: SharedString,
    tone: Tone,
    icon: Option<Icon>,
}

impl PillBadge {
    pub fn new(theme: GraphiteTheme, text: impl Into<SharedString>, tone: Tone) -> Self {
        Self {
            theme,
            text: text.into(),
            tone,
            icon: None,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
}

impl RenderOnce for PillBadge {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let palette = tone_palette(&self.theme, self.tone);
        let mut el = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.))
            .px(px(7.))
            .py(px(1.))
            .rounded(px(3.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.bg)
            .text_size(px(self.theme.type_scale.micro + 0.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.fg)
            .whitespace_nowrap();
        if let Some(icon) = self.icon {
            el = el.child(icon.text_color(palette.fg));
        }
        el.child(self.text)
    }
}

/// Quiet rounded count badge placed beside page titles, section heads or nav items.
#[derive(Clone, Copy, IntoElement)]
pub struct CountBadge {
    theme: GraphiteTheme,
    count: usize,
    tone: Option<Tone>,
}

impl CountBadge {
    pub fn new(theme: GraphiteTheme, count: usize) -> Self {
        Self {
            theme,
            count,
            tone: None,
        }
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }
}

impl RenderOnce for CountBadge {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (bg, fg) = match self.tone {
            Some(tone) => {
                let p = tone_palette(&self.theme, tone);
                (p.bg, p.fg)
            }
            None => (
                self.theme.row_active.to_hsla(),
                self.theme.fg_dim.to_hsla(),
            ),
        };
        div()
            .flex_none()
            .px(px(6.))
            .py(px(1.))
            .rounded(px(9.))
            .bg(bg)
            .text_size(px(self.theme.type_scale.micro))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .child(self.count.to_string())
    }
}

/// Keyboard shortcut keycap hint (monospace, canvas fill, subtle rule border).
#[derive(Clone, IntoElement)]
pub struct KbdPill {
    theme: GraphiteTheme,
    keys: SharedString,
}

impl KbdPill {
    pub fn new(theme: GraphiteTheme, keys: impl Into<SharedString>) -> Self {
        Self {
            theme,
            keys: keys.into(),
        }
    }
}

impl RenderOnce for KbdPill {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .flex_none()
            .px(px(5.))
            .py(px(1.))
            .rounded(px(3.))
            .border_1()
            .border_color(self.theme.rule_strong.to_hsla())
            .bg(self.theme.canvas.to_hsla())
            .font_family(MONO_FONT_FAMILY)
            .text_size(px(self.theme.type_scale.micro))
            .font_weight(FontWeight::MEDIUM)
            .text_color(self.theme.fg_dim.to_hsla())
            .whitespace_nowrap()
            .child(self.keys)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_palettes_use_translucent_washes_in_both_themes() {
        for theme in [GraphiteTheme::dark(), GraphiteTheme::light()] {
            for tone in [
                Tone::Neutral,
                Tone::Accent,
                Tone::Ok,
                Tone::Warn,
                Tone::Danger,
            ] {
                let p = tone_palette(&theme, tone);
                assert!(p.bg.a > 0.0 && p.bg.a <= 0.25, "{tone:?} bg alpha {}", p.bg.a);
                assert!(
                    p.border.a > 0.0 && p.border.a <= 0.6,
                    "{tone:?} border alpha {}",
                    p.border.a
                );
                assert!(p.fg.a >= 0.99);
            }
            assert_eq!(tone_palette(&theme, Tone::Ok).fg, theme.ok.to_hsla());
            assert_eq!(tone_palette(&theme, Tone::Warn).fg, theme.warn.to_hsla());
            assert_eq!(
                tone_palette(&theme, Tone::Danger).fg,
                theme.danger.to_hsla()
            );
            assert_eq!(
                tone_palette(&theme, Tone::Accent).fg,
                theme.accent.to_hsla()
            );
        }
    }

    #[test]
    fn status_dot_tone_maps_known_and_unknown_states() {
        assert_eq!(status_dot_tone(Some("running")), Some(Tone::Accent));
        assert_eq!(status_dot_tone(Some(" waiting_approval ")), Some(Tone::Warn));
        assert_eq!(status_dot_tone(Some("done")), Some(Tone::Ok));
        assert_eq!(status_dot_tone(Some("completed")), Some(Tone::Ok));
        assert_eq!(status_dot_tone(Some("failed")), Some(Tone::Danger));
        assert_eq!(status_dot_tone(Some("cancelled")), Some(Tone::Neutral));
        assert_eq!(status_dot_tone(Some("canceled")), Some(Tone::Neutral));
        assert_eq!(status_dot_tone(Some("unknown")), None);
        assert_eq!(status_dot_tone(None), None);
    }

    #[test]
    fn status_dot_color_matches_theme_semantics() {
        let dark = GraphiteTheme::dark();
        assert_eq!(
            status_dot_color(&dark, Some("running")),
            Some(dark.accent.to_hsla())
        );
        assert_eq!(
            status_dot_color(&dark, Some("failed")),
            Some(dark.danger.to_hsla())
        );
        assert_eq!(status_dot_color(&dark, None), None);
    }

    #[test]
    fn badge_builders_construct_without_window() {
        let dark = GraphiteTheme::dark();
        let dot = StatusDot::tone(&dark, Tone::Ok).size(2.0);
        assert_eq!(dot.size, 3.0);
        let _pill = PillBadge::new(dark, "Active", Tone::Ok);
        let _count = CountBadge::new(dark, 12).tone(Tone::Accent);
        let _kbd = KbdPill::new(dark, "Ctrl+K");
    }
}
