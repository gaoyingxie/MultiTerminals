//! IME preedit/composition state and the pi IME anchor.
//!
//! The GPUI view stores a [`CompositionState`] while the platform IME edits
//! (`replace_and_mark_text_in_range`), paints the preedit at the terminal
//! cursor cell (underlined), and asks [`pi_ime_anchor`] for the cell pi draws
//! its own inverse-video block cursor in, matching `piImeAnchor` in term.ts.
//! All logic here is pure and unit-tested.

use crate::terminal::GridSnapshot;

/// Active IME composition text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompositionState {
    /// Preedit text shown at the cursor but not yet sent to the PTY.
    pub text: String,
    /// Selected range within `text`, in UTF-16 code units (platform API units).
    pub selected: Option<(usize, usize)>,
}

impl CompositionState {
    pub fn is_active(&self) -> bool {
        !self.text.is_empty()
    }

    /// Replace the preedit. Empty text ends composition.
    pub fn update(&mut self, text: &str, selected_utf16: Option<(usize, usize)>) {
        self.text = text.to_owned();
        self.selected = selected_utf16;
        if self.text.is_empty() {
            self.selected = None;
        }
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.selected = None;
    }

    /// Take the committed text and reset the preedit.
    pub fn take_commit(&mut self, committed: &str) -> String {
        self.clear();
        committed.to_owned()
    }

    /// UTF-16 length of the preedit (what `marked_text_range` reports).
    pub fn utf16_len(&self) -> usize {
        self.text.encode_utf16().count()
    }

    /// Where the composition caret sits, in UTF-16 units (end of selection or
    /// end of text).
    pub fn caret_utf16(&self) -> usize {
        match self.selected {
            Some((_, end)) => end.min(self.utf16_len()),
            None => self.utf16_len(),
        }
    }

    /// Number of terminal cells the preedit occupies at the cursor, at most
    /// `max_cols`; a wide character counts two cells (unicode-width).
    pub fn cell_span(&self, max_cols: usize) -> usize {
        let width: usize = unicode_width::UnicodeWidthStr::width(self.text.as_str());
        width.min(max_cols)
    }
}

/// The cell pi is drawing its own block cursor in, scanning bottom-up: the
/// first inverse-video cell from the right in the current viewport, preferring
/// an inverse space (pi's filled cursor) over inverse text. Mirrors
/// `piImeAnchor` in term.ts. Returns `(row, col)` in viewport coordinates.
pub fn pi_ime_anchor(snapshot: &GridSnapshot) -> Option<(usize, usize)> {
    let mut fallback: Option<(usize, usize)> = None;
    for row in (0..snapshot.rows).rev() {
        for col in (0..snapshot.cols).rev() {
            let Some(cell) = snapshot.cell(row, col) else {
                continue;
            };
            if cell.spacer || !cell.reverse {
                continue;
            }
            if cell.ch == ' ' || cell.ch == '\0' {
                return Some((row, col));
            }
            if fallback.is_none() {
                fallback = Some((row, col));
            }
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preedit_updates_tracks_caret_and_cell_span() {
        let mut c = CompositionState::default();
        assert!(!c.is_active());
        c.update("ni", Some((0, 2)));
        assert!(c.is_active());
        assert_eq!(c.utf16_len(), 2);
        assert_eq!(c.caret_utf16(), 2);
        assert_eq!(c.cell_span(10), 2);

        c.update("你", None);
        assert_eq!(c.utf16_len(), 1);
        assert_eq!(c.caret_utf16(), 1);
        assert_eq!(c.cell_span(10), 2);
        assert_eq!(c.cell_span(1), 1);

        let committed = c.take_commit("你");
        assert_eq!(committed, "你");
        assert!(!c.is_active());
        assert_eq!(c.selected, None);
    }

    #[test]
    fn selected_range_clamps_and_clear_resets() {
        let mut c = CompositionState::default();
        c.update("abcdef", Some((4, 99)));
        assert_eq!(c.caret_utf16(), 6);
        c.update("ab", Some((0, 1)));
        assert_eq!(c.caret_utf16(), 1);
        c.update("", None);
        assert!(!c.is_active());
        assert_eq!(c.selected, None);
    }

    #[test]
    fn clear_discards_preedit() {
        let mut c = CompositionState::default();
        c.update("待定", Some((0, 2)));
        c.clear();
        assert!(!c.is_active());
        assert_eq!(c.utf16_len(), 0);
    }
}
