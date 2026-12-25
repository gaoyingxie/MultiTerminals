//! Scroll anchor bookkeeping for the virtualized chat timeline.
//!
//! `gpui::List` stores its scroll position as `(item_ix, offset_in_item)`.
//! Any structural change that reuses item indices for different rows (turn
//! folding, tool-run grouping, history prefix insertion, thread replacement)
//! must preserve the reader's anchor explicitly; otherwise `ListState::reset`
//! silently drops it and the list falls back to item 0 while off-bottom.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};

use gpui::{px, FollowMode, ListOffset, ListState};

use crate::view::state::{
    ChatMessage, ChatState, DisplayRow, Role, TimelineItem, ITEM_HEADER_HEIGHT, ITEM_PADDING,
    LINE_HEIGHT, META_SLOT_HEIGHT, META_SLOT_TOP_GAP,
};

const ROW_HEIGHT_HINT: f32 = ITEM_HEADER_HEIGHT + ITEM_PADDING + LINE_HEIGHT * 2.0 + META_SLOT_HEIGHT + META_SLOT_TOP_GAP;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RowKey {
    MessageId(String),
    MessageText {
        role: Role,
        len: usize,
        hash: u64,
    },
    ToolRun(String),
    SubagentRun(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// The list is (still) following the tail.
    Following,
    /// An off-bottom read position was preserved (possibly remapped).
    Preserved,
    /// A new/empty conversation starts at the bottom with follow-tail enabled.
    ResetToBottom,
}

impl SyncOutcome {
    pub fn reset_to_bottom(self) -> bool {
        matches!(self, Self::ResetToBottom)
    }

    pub fn following(self) -> bool {
        !matches!(self, Self::Preserved)
    }
}

#[derive(Clone, Copy, Debug)]
struct Anchor {
    row: usize,
    offset: f32,
    following: bool,
}

fn capture(list: &ListState) -> Anchor {
    let top = list.logical_scroll_top();
    Anchor {
        row: top.item_ix,
        offset: top.offset_in_item.as_f32(),
        following: list.is_following_tail(),
    }
}

fn row_key(row: &DisplayRow, timeline: &[TimelineItem], messages: &[ChatMessage]) -> RowKey {
    match row {
        DisplayRow::Item { item_index } => {
            let Some(item) = timeline.get(*item_index) else {
                return RowKey::MessageText {
                    role: Role::System,
                    len: 0,
                    hash: 0,
                };
            };
            if let Some(id) = item
                .indices
                .first()
                .and_then(|&index| messages.get(index))
                .and_then(|message| message.id.as_deref())
                .filter(|id| !id.is_empty())
            {
                return RowKey::MessageId(id.to_string());
            }
            let mut hasher = DefaultHasher::new();
            item.role.hash(&mut hasher);
            item.text.hash(&mut hasher);
            RowKey::MessageText {
                role: item.role,
                len: item.text.len(),
                hash: hasher.finish(),
            }
        }
        DisplayRow::ToolRun { id, .. } => RowKey::ToolRun(id.clone()),
        DisplayRow::SubagentRun { id, .. } => RowKey::SubagentRun(id.clone()),
    }
}

fn row_keys(
    rows: &[DisplayRow],
    timeline: &[TimelineItem],
    messages: &[ChatMessage],
) -> Vec<RowKey> {
    rows.iter()
        .map(|row| row_key(row, timeline, messages))
        .collect()
}

fn rows_related(old_keys: &[RowKey], new_keys: &[RowKey]) -> bool {
    let new_set: HashSet<&RowKey> = new_keys.iter().collect();
    old_keys.iter().any(|key| new_set.contains(key))
}


fn remap_row(old_keys: &[RowKey], new_keys: &[RowKey], old_row: usize) -> usize {
    let new_len = new_keys.len();
    if new_len == 0 {
        return 0;
    }
    if old_row >= old_keys.len() {
        return new_len;
    }
    let find = |key: &RowKey| -> Option<usize> {
        let mut best: Option<usize> = None;
        let mut best_distance = usize::MAX;
        for (index, candidate) in new_keys.iter().enumerate() {
            if candidate == key {
                let distance = index.abs_diff(old_row);
                if distance < best_distance {
                    best = Some(index);
                    best_distance = distance;
                }
            }
        }
        best
    };
    if let Some(index) = find(&old_keys[old_row]) {
        return index;
    }
    for delta in 1..=old_keys.len() {
        if let Some(index) = old_row.checked_sub(delta) {
            if let Some(found) = find(&old_keys[index]) {
                return found;
            }
        }
        if let Some(index) = old_row.checked_add(delta) {
            let Some(key) = old_keys.get(index) else {
                break;
            };
            if let Some(found) = find(key) {
                return found;
            }
        }
    }
    old_row.min(new_len.saturating_sub(1))
}

fn first_affected_row(
    rows: &[DisplayRow],
    timeline: &[TimelineItem],
    from_message: usize,
) -> usize {
    let item_affected = |item_index: &usize| {
        timeline
            .get(*item_index)
            .is_some_and(|item| item.indices.iter().any(|&index| index >= from_message))
    };
    for (row_index, row) in rows.iter().enumerate() {
        let affected = match row {
            DisplayRow::Item { item_index } => item_affected(item_index),
            DisplayRow::ToolRun { item_indices, .. }
            | DisplayRow::SubagentRun { item_indices, .. } => {
                item_indices.iter().any(item_affected)
            }
        };
        if affected {
            return row_index;
        }
    }
    rows.len()
}

/// Owns the timeline [`ListState`] together with the previous row structure,
/// so mutations can preserve an off-bottom anchor and remeasure only the tail.
pub struct TimelineScroll {
    list: ListState,
    len: usize,
    rows: Vec<DisplayRow>,
    keys: Vec<RowKey>,
}

impl TimelineScroll {
    pub fn new() -> Self {
        let list = ListState::new(0, gpui::ListAlignment::Top, px(400.))
            .with_uniform_item_height(px(ROW_HEIGHT_HINT));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            list,
            len: 0,
            rows: Vec::new(),
            keys: Vec::new(),
        }
    }

    pub fn handle(&self) -> ListState {
        self.list.clone()
    }


    pub fn is_following(&self) -> bool {
        self.list.is_following_tail()
    }

    pub fn scroll_by(&self, delta_px: f32) {
        self.list.scroll_by(px(delta_px));
    }

    pub fn follow_tail(&self) {
        self.list.set_follow_mode(FollowMode::Tail);
    }

    /// Jump so `row` sits at the top of the viewport, leaving follow-tail.
    pub fn jump_to_row(&self, row: usize) {
        if self.len == 0 {
            return;
        }
        let target = row.min(self.len - 1);
        self.list.pause_following_tail();
        self.list.scroll_to(ListOffset {
            item_ix: target,
            offset_in_item: px(0.),
        });
    }

    pub fn reset_session(&mut self) {
        self.reset_items(0);
        self.list.set_follow_mode(FollowMode::Tail);
        self.len = 0;
        self.rows.clear();
        self.keys.clear();
    }

    fn reset_items(&self, len: usize) {
        self.list
            .reset_with_uniform_height(len, px(ROW_HEIGHT_HINT));
    }

    fn reset_bottom(&mut self, rows: &[DisplayRow], keys: Vec<RowKey>) {
        self.reset_items(rows.len());
        self.list.set_follow_mode(FollowMode::Tail);
        self.len = rows.len();
        self.rows = rows.to_vec();
        self.keys = keys;
    }

    fn store(&mut self, rows: &[DisplayRow], keys: Vec<RowKey>) {
        self.len = rows.len();
        self.rows = rows.to_vec();
        self.keys = keys;
    }

    fn refresh_keys_from(&mut self, state: &ChatState, from: usize) {
        let rows = state.display_rows();
        let keys = row_keys(
            &rows[from..],
            state.timeline(),
            state.messages(),
        );
        self.keys.truncate(from);
        self.keys.extend(keys);
    }

    fn following_outcome(&self) -> SyncOutcome {
        if self.list.is_following_tail() {
            SyncOutcome::Following
        } else {
            SyncOutcome::Preserved
        }
    }

    /// Streaming text delta: same row structure only remeasures the tail row.
    pub fn remeasure_row(&self, row: usize) -> Option<std::ops::Range<usize>> {
        let range = (row < self.len).then_some(row..row + 1)?;
        self.list.remeasure_items(range.clone());
        Some(range)
    }

    pub fn sync_streaming(&mut self, state: &ChatState) -> SyncOutcome {
        let rows = state.display_rows();
        if self.len == rows.len() && self.rows.as_slice() == rows {
            if !rows.is_empty() {
                let last = rows.len() - 1;
                self.list.remeasure_items(last..rows.len());
                self.refresh_keys_from(state, last);
            }
            return self.following_outcome();
        }
        self.sync_structural(state)
    }

    /// Tail replacement after `ChatState::patch_messages`.
    pub fn sync_patch(&mut self, state: &ChatState, prefix_len: usize) -> SyncOutcome {
        let rows = state.display_rows();
        if self.len == rows.len() && self.rows.as_slice() == rows {
            let from = first_affected_row(rows, state.timeline(), prefix_len);
            if from < rows.len() {
                self.list.remeasure_items(from..rows.len());
                self.refresh_keys_from(state, from);
            }
            return self.following_outcome();
        }
        self.sync_structural(state)
    }

    /// Display-only mutations (busy flip, turn fold, tool-run toggle). Turn
    /// status headers have a fixed height, so phase/clock updates need no
    /// remeasure when the display-row structure is unchanged.
    pub fn sync_general(&mut self, state: &ChatState) -> SyncOutcome {
        let rows = state.display_rows();
        if self.len == rows.len() && self.rows.as_slice() == rows {
            if !rows.is_empty() {
                self.refresh_keys_from(state, 0);
            }
            return self.following_outcome();
        }
        self.sync_structural(state)
    }

    /// Whole-transcript replacement (`set_messages`).
    pub fn sync_replace(&mut self, state: &ChatState) -> SyncOutcome {
        let rows = state.display_rows();
        if rows.is_empty() {
            self.reset_bottom(rows, Vec::new());
            return SyncOutcome::ResetToBottom;
        }
        let keys = row_keys(rows, state.timeline(), state.messages());
        if self.len == 0 || !rows_related(&self.keys, &keys) {
            self.reset_bottom(rows, keys);
            return SyncOutcome::ResetToBottom;
        }
        if self.len == rows.len() && self.rows.as_slice() == rows {
            let from = self
                .keys
                .iter()
                .zip(keys.iter())
                .position(|(old, new)| old != new)
                .unwrap_or(rows.len());
            if from < rows.len() {
                self.list.remeasure_items(from..rows.len());
            }
            self.keys = keys;
            return self.following_outcome();
        }
        self.apply_structural(rows, keys)
    }

    fn sync_structural(&mut self, state: &ChatState) -> SyncOutcome {
        let rows = state.display_rows();
        let keys = row_keys(rows, state.timeline(), state.messages());
        self.apply_structural(rows, keys)
    }

    fn apply_structural(&mut self, rows: &[DisplayRow], keys: Vec<RowKey>) -> SyncOutcome {
        let new_len = rows.len();
        if new_len == 0 {
            self.reset_bottom(rows, keys);
            return SyncOutcome::ResetToBottom;
        }
        if self.len == 0 {
            self.reset_bottom(rows, keys);
            return SyncOutcome::ResetToBottom;
        }
        let anchor = capture(&self.list);
        if anchor.following {
            if new_len > self.len
                && self.rows.as_slice() == &rows[..self.len]
                && self.keys.as_slice() == &keys[..self.len]
            {
                self.list.splice(self.len..self.len, new_len - self.len);
            } else {
                self.reset_items(new_len);
                self.list.set_follow_mode(FollowMode::Tail);
            }
            self.store(rows, keys);
            return SyncOutcome::Following;
        }
        if new_len > self.len
            && self.rows.as_slice() == &rows[..self.len]
            && self.keys.as_slice() == &keys[..self.len]
        {
            self.list.splice(self.len..self.len, new_len - self.len);
            self.store(rows, keys);
            return SyncOutcome::Preserved;
        }
        let new_row = remap_row(&self.keys, &keys, anchor.row);
        self.reset_items(new_len);
        let offset = if anchor.offset.is_finite() {
            anchor.offset.max(0.0)
        } else {
            0.0
        };
        self.list.scroll_to(ListOffset {
            item_ix: new_row.min(new_len),
            offset_in_item: px(offset),
        });
        self.store(rows, keys);
        SyncOutcome::Preserved
    }
}

#[cfg(test)]
#[path = "timeline_scroll_tests.rs"]
mod tests;
