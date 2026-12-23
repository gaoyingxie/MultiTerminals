//! DEC mode 2031 + minimum contrast floor, ported from `src/renderer/color-scheme.ts`.
//!
//! Why this exists: a TUI cannot see the canvas it is drawn on. Claude Code
//! 2.1.278 writes `\x1b[?2004h\x1b[?2031h\x1b[?1004h` on entering raw mode and
//! parses exactly `\x1b[?997;([12])n` for the answer (1 = dark, 2 = light). A
//! terminal that stays silent leaves it on its default dark palette for the
//! whole session, which is invisible in the dark theme and unreadable in light.
//!
//! **The parser parses; this module decides.** Finding the toggles in the byte
//! stream (7-bit `ESC [` and 8-bit CSI, sequences split across chunks) is the
//! terminal parser's contract. What is left here is genuinely ours:
//!
//!   - A chunk's LAST toggle decides. A handler fires per sequence; the child's
//!     state is what it ends the chunk in. So [`record_toggle`] only records,
//!     and the chunk is settled once by [`flush_chunk`].
//!   - A subscribe is a REQUEST, answered every time, even when the scheme is
//!     the one this child was last told.
//!   - An unsubscribe is answered with silence (a report at a cooked prompt is
//!     echoed as literal text).
//!
//! The other half of "a TUI cannot see its canvas" is the contrast floor:
//! truecolor (`SGR 38;2;...`, which Claude Code uses for syntax) names a colour
//! outright and never consults the ANSI set. Those values were picked against
//! the dark canvas; on a light one they land at ~1.3:1. The floor is the only
//! lever, and it is per-cell: the terminal walks a foreground toward its cell's
//! background until the ratio is met.

use crate::color::ColorScheme;

/// What a program inside the terminal has been told, and any toggle seen since
/// the last settled chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColorSchemeState {
    /// The child asked for reports (DECSET 2031) and has not withdrawn.
    pub subscribed: bool,
    /// Scheme it was last told, so a repaint that changes nothing sends nothing.
    pub reported: Option<ColorScheme>,
    /// A mode-2031 toggle seen while the current chunk was being parsed, not yet
    /// acted on. `None` = none seen. This is what lets a handler that fires per
    /// sequence be settled once per chunk, so the last toggle wins.
    pub pending: Option<bool>,
}

pub const INITIAL_COLOR_SCHEME_STATE: ColorSchemeState = ColorSchemeState {
    subscribed: false,
    reported: None,
    pending: None,
};

/// One parameter of a private-mode set/reset (`CSI ? … h` / `CSI ? … l`).
///
/// xterm hands sub-parameters over as nested arrays; a sub-parameter is not a
/// mode number and must not be read as one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeParam {
    Number(u32),
    Sub(Vec<u32>),
}

impl From<u32> for ModeParam {
    fn from(value: u32) -> Self {
        Self::Number(value)
    }
}

/// 4.5 is WCAG AA, the floor the stylesheet holds itself to on the light
/// canvas. Dark keeps Orca's 3: a dark palette spends contrast deliberately
/// (its foreground was pulled DOWN from #dcdce0 because 13.6:1 was harsher
/// than it needed to be), and a floor at AA would repaint dim text back up.
pub const LIGHT_MIN_CONTRAST: f32 = 4.5;
pub const DARK_MIN_CONTRAST: f32 = 3.0;

/// The contrast floor for a palette.
pub const fn minimum_contrast_for(scheme: ColorScheme) -> f32 {
    match scheme {
        ColorScheme::Light => LIGHT_MIN_CONTRAST,
        ColorScheme::Dark => DARK_MIN_CONTRAST,
    }
}

/// The report body: `CSI ? 997 ; 1 n` dark, `... ; 2 n` light.
///
/// The numbers are the protocol's, not ours — 997 is the report and the second
/// parameter is the scheme. Claude Code's parser is `/^\x1b\[\?997;([12])n$/`.
pub const fn color_scheme_report(scheme: ColorScheme) -> &'static str {
    match scheme {
        ColorScheme::Dark => "\x1b[?997;1n",
        ColorScheme::Light => "\x1b[?997;2n",
    }
}

/// Record one private-mode set/reset the parser saw, if it mentions 2031.
///
/// `subscribe` is the handler's own reading of the final byte — `h` sets the
/// mode, `l` resets it. Called for EVERY private-mode set/reset, because the
/// handler cannot know which ones matter without doing this scan anyway.
///
/// Combined lists are real and must be read as a whole: `CSI ?2004;2031h` is
/// how a TUI that already wants bracketed paste asks for both at once, so a
/// 2031 that is not the FIRST parameter still counts. Every parameter is
/// compared, and a sub-parameter is not a mode number at all.
pub fn record_toggle(
    state: ColorSchemeState,
    params: &[ModeParam],
    subscribe: bool,
) -> ColorSchemeState {
    let mentions = params
        .iter()
        .any(|p| matches!(p, ModeParam::Number(n) if *n == 2031));
    if !mentions {
        return state;
    }
    ColorSchemeState {
        pending: Some(subscribe),
        ..state
    }
}

/// Settle one chunk: act on the LAST mode-2031 toggle it contained, if any.
///
/// Runs once per chunk, from the terminal's write callback — that is what makes
/// the last toggle win (see [`ColorSchemeState::pending`]).
pub fn flush_chunk(
    state: ColorSchemeState,
    scheme: ColorScheme,
) -> (ColorSchemeState, Option<&'static str>) {
    match state.pending {
        None => (state, None),
        Some(true) => {
            // A subscribe is a REQUEST, so it is always answered — even when
            // the scheme is the one this child was last told. A child that
            // re-arms has no memory of the earlier answer.
            (
                ColorSchemeState {
                    subscribed: true,
                    reported: Some(scheme),
                    pending: None,
                },
                Some(color_scheme_report(scheme)),
            )
        }
        Some(false) => {
            // Back to cooked: nothing is listening, and the report would be
            // echoed onto the next prompt as literal `^[[?997;2n`.
            (INITIAL_COLOR_SCHEME_STATE, None)
        }
    }
}

/// What to write to the child, if anything, after the app repainted in `scheme`.
pub fn observe_theme(
    state: ColorSchemeState,
    scheme: ColorScheme,
) -> (ColorSchemeState, Option<&'static str>) {
    if !state.subscribed || state.reported == Some(scheme) {
        return (state, None);
    }
    (
        ColorSchemeState {
            reported: Some(scheme),
            ..state
        },
        Some(color_scheme_report(scheme)),
    )
}

/// Convenience: the mode number this module cares about.
pub const MODE_2031: ModeParam = ModeParam::Number(2031);

#[cfg(test)]
mod tests {
    use super::*;
    use ColorScheme::{Dark, Light};

    fn set(params: &[u32]) -> Vec<ModeParam> {
        params.iter().copied().map(ModeParam::Number).collect()
    }

    fn reset(params: &[u32]) -> Vec<ModeParam> {
        set(params)
    }

    /// One toggle as the parser hands it to the handler.
    struct Toggle {
        params: Vec<ModeParam>,
        subscribe: bool,
    }

    fn subscribe() -> Toggle {
        Toggle {
            params: set(&[2031]),
            subscribe: true,
        }
    }

    fn unsubscribe() -> Toggle {
        Toggle {
            params: reset(&[2031]),
            subscribe: false,
        }
    }

    /// Feed a session's output through, one chunk at a time. A chunk is a list
    /// of toggles and is settled once, the way the terminal settles it from the
    /// write callback.
    fn feed(chunks: &[Vec<Toggle>], scheme: ColorScheme) -> (ColorSchemeState, Vec<&'static str>) {
        let mut state = INITIAL_COLOR_SCHEME_STATE;
        let mut reports = Vec::new();
        for chunk in chunks {
            for toggle in chunk {
                state = record_toggle(state, &toggle.params, toggle.subscribe);
            }
            let (next, report) = flush_chunk(state, scheme);
            state = next;
            if let Some(report) = report {
                reports.push(report);
            }
        }
        (state, reports)
    }

    fn toggle(params: &[u32], subscribe: bool) -> Toggle {
        Toggle {
            params: set(params),
            subscribe,
        }
    }

    // ---------------------------------------------------------- the vocabulary

    #[test]
    fn dark_is_csi_997_1n() {
        assert_eq!(color_scheme_report(Dark), "\x1b[?997;1n");
    }

    #[test]
    fn light_is_csi_997_2n() {
        // The one Claude Code needs to leave its dark default.
        assert_eq!(color_scheme_report(Light), "\x1b[?997;2n");
    }

    // ------------------------------------------------------------ subscribing

    #[test]
    fn a_subscribe_is_reported_the_current_scheme_at_once() {
        // The whole raw-mode prologue: bracketed paste, the scheme subscribe,
        // focus reporting. Only the middle one is ours.
        let (state, reports) = feed(
            &[vec![
                toggle(&[2004], true),
                subscribe(),
                toggle(&[1004], true),
            ]],
            Light,
        );
        assert_eq!(reports, vec!["\x1b[?997;2n"]);
        assert!(state.subscribed);
        assert_eq!(state.reported, Some(Light));
    }

    #[test]
    fn the_same_subscribe_in_the_dark_theme_reports_dark() {
        let (_, reports) = feed(&[vec![subscribe()]], Dark);
        assert_eq!(reports, vec!["\x1b[?997;1n"]);
    }

    #[test]
    fn a_re_arm_is_answered_again_even_when_nothing_changed() {
        // Raw mode is entered and left for every command; on the way back in
        // the child is asking fresh and has no memory of the last answer.
        let (_, reports) = feed(&[vec![subscribe()], vec![subscribe()]], Light);
        assert_eq!(reports, vec!["\x1b[?997;2n", "\x1b[?997;2n"]);
    }

    #[test]
    fn combined_toggles_count() {
        let (state, reports) = feed(&[vec![toggle(&[2004, 2031], true)]], Dark);
        assert_eq!(reports, vec!["\x1b[?997;1n"]);
        assert!(state.subscribed);
    }

    #[test]
    fn a_2031_that_is_not_the_first_parameter_still_counts() {
        let (state, _) = feed(&[vec![toggle(&[1004, 2004, 2031], true)]], Light);
        assert!(state.subscribed);
    }

    #[test]
    fn a_sub_parameter_is_not_a_mode_number() {
        // 2031 inside a sub-parameter is not a request for this mode.
        let state = record_toggle(
            INITIAL_COLOR_SCHEME_STATE,
            &[ModeParam::Sub(vec![2031])],
            true,
        );
        assert!(!state.subscribed);
        assert_eq!(state.pending, None);
        let (state, reports) = feed(
            &[vec![Toggle {
                params: vec![ModeParam::Sub(vec![2031])],
                subscribe: true,
            }]],
            Dark,
        );
        assert!(!state.subscribed);
        assert!(reports.is_empty());
    }

    // ------------------------------------------------------------ withdrawing

    #[test]
    fn a_withdraw_stops_the_reports() {
        let (state, reports) = feed(&[vec![subscribe()], vec![unsubscribe()]], Light);
        assert_eq!(reports, vec!["\x1b[?997;2n"]);
        assert!(!state.subscribed);
    }

    #[test]
    fn subscribe_and_withdraw_in_one_write_leave_nothing_behind() {
        // The child ends cooked; only the LAST toggle in a chunk is acted on.
        let (state, reports) = feed(&[vec![subscribe(), unsubscribe()]], Light);
        assert!(reports.is_empty());
        assert!(!state.subscribed);
    }

    #[test]
    fn withdraw_then_subscribe_in_the_same_chunk_subscribes() {
        let (state, _) = feed(&[vec![unsubscribe(), subscribe()]], Light);
        assert!(state.subscribed);
    }

    #[test]
    fn an_unrelated_mode_toggle_is_not_a_subscription() {
        let (state, reports) = feed(
            &[vec![
                toggle(&[1000], true),
                toggle(&[1006], true),
                toggle(&[1049], true),
            ]],
            Dark,
        );
        assert!(!state.subscribed);
        assert!(reports.is_empty());
    }

    #[test]
    fn mode_20310_is_not_2031() {
        let (state, _) = feed(&[vec![toggle(&[20310], true)]], Dark);
        assert!(!state.subscribed);
    }

    #[test]
    fn a_chunk_with_no_toggle_of_ours_settles_to_nothing() {
        let (state, reports) = feed(&[vec![toggle(&[1000], true), toggle(&[25], true)]], Dark);
        assert!(reports.is_empty());
        assert_eq!(state.pending, None);
        assert!(!state.subscribed);
    }

    // ----------------------------------------------------------- theme changes

    #[test]
    fn a_subscriber_is_told_about_a_theme_change() {
        let (state, _) = feed(&[vec![subscribe()]], Dark);
        let (state, report) = observe_theme(state, Light);
        assert_eq!(report, Some("\x1b[?997;2n"));
        assert_eq!(state.reported, Some(Light));
    }

    #[test]
    fn a_repaint_to_the_same_scheme_says_nothing() {
        let (state, _) = feed(&[vec![subscribe()]], Dark);
        let (_, report) = observe_theme(state, Dark);
        assert_eq!(report, None);
    }

    #[test]
    fn a_terminal_nobody_subscribed_in_is_never_written_to() {
        let (_, report) = observe_theme(INITIAL_COLOR_SCHEME_STATE, Light);
        assert_eq!(report, None);
    }

    #[test]
    fn withdrawn_is_as_good_as_never_subscribed() {
        let (state, _) = feed(&[vec![subscribe(), unsubscribe()]], Dark);
        let (_, report) = observe_theme(state, Light);
        assert_eq!(report, None);
    }

    #[test]
    fn dark_light_dark_reports_twice() {
        let (mut state, _) = feed(&[vec![subscribe()]], Dark);
        let (next, to_light) = observe_theme(state, Light);
        state = next;
        let (_, to_dark) = observe_theme(state, Dark);
        assert_eq!(to_light, Some("\x1b[?997;2n"));
        assert_eq!(to_dark, Some("\x1b[?997;1n"));
    }

    // ------------------------------------------------------------ contrast floor

    #[test]
    fn the_light_canvas_gets_the_aa_floor() {
        assert_eq!(minimum_contrast_for(Light), 4.5);
    }

    #[test]
    fn the_dark_canvas_keeps_its_deliberately_dim_text() {
        assert_eq!(minimum_contrast_for(Dark), 3.0);
        assert!(minimum_contrast_for(Dark) < minimum_contrast_for(Light));
    }

    #[test]
    fn both_values_are_inside_xterm_valid_range_above_off() {
        // xterm clamps to [1, 21] and 1 means "never adjust".
        for scheme in [Dark, Light] {
            let floor = minimum_contrast_for(scheme);
            assert!(floor > 1.0 && floor <= 21.0, "{scheme:?} -> {floor}");
        }
    }

    #[test]
    fn mode_2031_constant_matches_the_protocol() {
        assert_eq!(MODE_2031, ModeParam::Number(2031));
    }
}
