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
use std::ops::Range;

use gpui::{px, FollowMode, ListOffset, ListState};

use crate::view::state::{
    ChatState, DisplayRow, TimelineItem, ITEM_HEADER_HEIGHT, ITEM_PADDING, LINE_HEIGHT,
    META_SLOT_HEIGHT, META_SLOT_TOP_GAP,
};

const ROW_HEIGHT_HINT: f32 = ITEM_HEADER_HEIGHT + ITEM_PADDING + LINE_HEIGHT * 2.0 + META_SLOT_HEIGHT + META_SLOT_TOP_GAP;
const TIMELINE_OVERDRAW_PX: f32 = 1600.0;
pub const BACK_TO_BOTTOM_THRESHOLD_PX: f32 = 48.0;
pub const BOTTOM_REARM_THRESHOLD_PX: f32 = 4.0;
pub const JUMP_ARRIVE_TOLERANCE_PX: f32 = 2.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewportSnapshot {
    pub visible_range: Range<usize>, pub reading_row: usize, pub top_item: usize, pub top_offset_px: i32, pub following_tail: bool,
}

pub fn viewport_snapshot(list: &ListState) -> ViewportSnapshot {
    let (count, following_tail) = (list.item_count(), list.is_following_tail());
    if count == 0 {
        return ViewportSnapshot { visible_range: 0..0, reading_row: 0, top_item: 0, top_offset_px: 0, following_tail };
    }
    let top = list.logical_scroll_top();
    let (start, top_offset_px) = (top.item_ix.min(count - 1), top.offset_in_item.as_f32().round() as i32);
    let viewport = list.viewport_bounds();
    let vp_h = viewport.size.height;
    if vp_h <= px(0.) {
        return ViewportSnapshot { visible_range: start..(start + 1).min(count), reading_row: start, top_item: top.item_ix, top_offset_px, following_tail };
    }
    let (vp_bottom, probe_y) = (viewport.bottom(), viewport.top() + vp_h * 0.25);
    let (mut end, mut reading, mut found_probe) = (start, start, false);
    for ix in start..count {
        let Some(bounds) = list.bounds_for_item(ix) else { break };
        if bounds.top() >= vp_bottom { break; }
        end = ix + 1;
        if !found_probe && bounds.bottom() > probe_y { reading = ix; found_probe = true; }
    }
    if end <= start { end = (start + 1).min(count); }
    if !found_probe { reading = end.saturating_sub(1); }
    ViewportSnapshot { visible_range: start..end, reading_row: reading, top_item: top.item_ix, top_offset_px, following_tail }
}

pub fn distance_from_bottom(list: &ListState) -> Option<f32> {
    let max_y = f32::from(list.max_offset_for_scrollbar().y);
    if max_y <= 0.5 { return None; }
    Some((max_y + f32::from(list.scroll_px_offset_for_scrollbar().y)).max(0.0))
}

pub fn is_within_bottom(list: &ListState, threshold_px: f32) -> bool {
    distance_from_bottom(list).is_some_and(|d| d <= threshold_px)
}

pub fn row_rel_top(list: &ListState, row: usize) -> Option<f32> {
    let vp = list.viewport_bounds();
    if vp.size.height <= px(0.) { return None; }
    list.bounds_for_item(row).map(|b| f32::from(b.top() - vp.top()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JumpTarget { Row(usize), Tail }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowIntent {
    Following, DetachedByReader, JumpSettling { target: JumpTarget, arrived: bool, generation: u64 },
}
impl FollowIntent {
    pub fn is_following(self) -> bool { matches!(self, Self::Following) }
    pub fn is_settling(self) -> bool { matches!(self, Self::JumpSettling { .. }) }
}

pub fn jump_has_arrived(target: JumpTarget, snap: &ViewportSnapshot, dist_from_bottom: Option<f32>, target_ready: bool) -> bool {
    if !target_ready { return false; }
    match target {
        JumpTarget::Tail => dist_from_bottom.is_none_or(|d| d <= JUMP_ARRIVE_TOLERANCE_PX),
        JumpTarget::Row(row) => (snap.top_item == row && snap.top_offset_px.abs() <= JUMP_ARRIVE_TOLERANCE_PX as i32)
            || (dist_from_bottom.is_some_and(|d| d <= JUMP_ARRIVE_TOLERANCE_PX) && snap.visible_range.contains(&row)),
    }
}

pub fn show_back_to_bottom(intent: FollowIntent, dist_from_bottom: Option<f32>, new_messages: usize) -> bool {
    new_messages > 0 || (!intent.is_following() && dist_from_bottom.is_some_and(|d| d > BACK_TO_BOTTOM_THRESHOLD_PX))
}

pub fn should_highlight_last_mark(intent: FollowIntent, dist_from_bottom: Option<f32>, has_rail_latch: bool) -> bool {
    !intent.is_settling() && !has_rail_latch && (intent.is_following() || dist_from_bottom.is_some_and(|d| d <= BOTTOM_REARM_THRESHOLD_PX))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PendingUpwardAnchor { pub row: usize, pub used_height: f32, pub from_bottom: f32 }

pub fn detect_unmeasured_upward_entry(list: &ListState, pre: Option<(usize, f32, f32)>) -> Option<PendingUpwardAnchor> {
    let (pre_item, pre_offset, pre_y) = pre?;
    let after = list.logical_scroll_top();
    if after.item_ix >= pre_item || list.bounds_for_item(after.item_ix).is_some() { return None; }
    let (after_offset, after_y) = (f32::from(after.offset_in_item), -f32::from(list.scroll_px_offset_for_scrollbar().y));
    let used_height = if after.item_ix + 1 == pre_item { ((pre_y - pre_offset) - (after_y - after_offset)).max(0.0) }
        else { ROW_HEIGHT_HINT.max(after_offset) };
    Some(PendingUpwardAnchor { row: after.item_ix, used_height, from_bottom: (used_height - after_offset).max(0.0) })
}

pub fn compensate_upward_unmeasured(pending: PendingUpwardAnchor, real_height: f32) -> Option<f32> {
    if !real_height.is_finite() || (real_height - pending.used_height).abs() <= JUMP_ARRIVE_TOLERANCE_PX { return None; }
    Some((real_height - pending.from_bottom).clamp(0.0, real_height))
}

pub fn resolve_pending_upward_anchor(list: &ListState, slot: &std::cell::Cell<Option<PendingUpwardAnchor>>) -> bool {
    let Some(pending) = slot.get() else { return false };
    if list.logical_scroll_top().item_ix != pending.row { slot.set(None); return false; }
    let Some(b) = list.bounds_for_item(pending.row) else { return false };
    slot.set(None);
    let Some(off) = compensate_upward_unmeasured(pending, f32::from(b.size.height)) else { return false };
    list.scroll_to(ListOffset { item_ix: pending.row, offset_in_item: px(off) });
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum RowKey { MessageId(String), Local(u64), ToolRun(String), SubagentRun(String) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncOutcome { Following, Preserved, ResetToBottom }
impl SyncOutcome {
    pub fn reset_to_bottom(self) -> bool { matches!(self, Self::ResetToBottom) }
    pub fn following(self) -> bool { !matches!(self, Self::Preserved) }
}

#[derive(Clone, Copy, Debug)]
struct Anchor { row: usize, offset: f32, following: bool }

fn capture(list: &ListState) -> Anchor {
    let top = list.logical_scroll_top();
    Anchor { row: top.item_ix, offset: top.offset_in_item.as_f32(), following: list.is_following_tail() }
}

fn row_key(row: &DisplayRow, state: &ChatState) -> RowKey {
    match row {
        DisplayRow::Item { item_index } => {
            let first = state.timeline().get(*item_index).and_then(|item| item.indices.first().copied());
            if let Some(id) = first.and_then(|i| state.messages().get(i)).and_then(|m| m.id.as_deref()).filter(|id| !id.is_empty()) {
                return RowKey::MessageId(id.to_string());
            }
            RowKey::Local(first.and_then(|i| state.message_local_id(i)).unwrap_or(0))
        }
        DisplayRow::ToolRun { id, .. } => RowKey::ToolRun(id.clone()),
        DisplayRow::SubagentRun { id, .. } => RowKey::SubagentRun(id.clone()),
    }
}

fn row_sig(row: &DisplayRow, timeline: &[TimelineItem]) -> u64 {
    let mut h = DefaultHasher::new();
    match row {
        DisplayRow::Item { item_index } => { if let Some(it) = timeline.get(*item_index) { it.role.hash(&mut h); it.text.hash(&mut h); } }
        DisplayRow::ToolRun { item_indices, .. } | DisplayRow::SubagentRun { item_indices, .. } => {
            for &ix in item_indices { if let Some(it) = timeline.get(ix) { it.text.hash(&mut h); } }
        }
    }
    h.finish()
}

fn row_keys_and_sigs(rows: &[DisplayRow], state: &ChatState) -> (Vec<RowKey>, Vec<u64>) {
    (rows.iter().map(|r| row_key(r, state)).collect(), rows.iter().map(|r| row_sig(r, state.timeline())).collect())
}

fn rows_related(old_keys: &[RowKey], new_keys: &[RowKey]) -> bool {
    let new_set: HashSet<&RowKey> = new_keys.iter().collect();
    old_keys.iter().any(|key| new_set.contains(key))
}

fn same_row_slot(old: &DisplayRow, new: &DisplayRow) -> bool {
    matches!((old, new), (DisplayRow::Item { item_index: a }, DisplayRow::Item { item_index: b }) if a == b)
        || matches!((old, new), (DisplayRow::ToolRun { id: a, .. }, DisplayRow::ToolRun { id: b, .. }) | (DisplayRow::SubagentRun { id: a, .. }, DisplayRow::SubagentRun { id: b, .. }) if a == b)
}

fn row_run_changed(old: &DisplayRow, new: &DisplayRow) -> bool {
    matches!((old, new), (DisplayRow::ToolRun { id: a, item_indices: ia }, DisplayRow::ToolRun { id: b, item_indices: ib }) | (DisplayRow::SubagentRun { id: a, item_indices: ia }, DisplayRow::SubagentRun { id: b, item_indices: ib }) if a == b && ia != ib)
}

fn remap_row_with_match(old_keys: &[RowKey], new_keys: &[RowKey], old_row: usize) -> (usize, bool) {
    let new_len = new_keys.len();
    if new_len == 0 { return (0, false); }
    if old_row >= old_keys.len() { return (new_len, false); }
    let find = |key: &RowKey| new_keys.iter().enumerate().filter(|(_, c)| *c == key).min_by_key(|(i, _)| i.abs_diff(old_row)).map(|(i, _)| i);
    if let Some(index) = find(&old_keys[old_row]) { return (index, true); }
    for delta in 1..=old_keys.len() {
        if let Some(found) = old_row.checked_sub(delta).and_then(|i| find(&old_keys[i])) { return (found, false); }
        if let Some(found) = old_row.checked_add(delta).and_then(|i| old_keys.get(i)).and_then(find) { return (found, false); }
    }
    (old_row.min(new_len.saturating_sub(1)), false)
}

fn first_affected_row(rows: &[DisplayRow], timeline: &[TimelineItem], from_message: usize) -> usize {
    let item_affected = |ix: &usize| timeline.get(*ix).is_some_and(|item| item.indices.iter().any(|&i| i >= from_message));
    rows.iter().position(|row| match row {
        DisplayRow::Item { item_index } => item_affected(item_index),
        DisplayRow::ToolRun { item_indices, .. } | DisplayRow::SubagentRun { item_indices, .. } => item_indices.iter().any(item_affected),
    }).unwrap_or(rows.len())
}

/// Owns the timeline [`ListState`] together with the previous row structure,
/// so mutations can preserve an off-bottom anchor and remeasure only the tail.
pub struct TimelineScroll {
    list: ListState,
    len: usize,
    rows: Vec<DisplayRow>,
    keys: Vec<RowKey>,
    sigs: Vec<u64>,
    #[cfg(test)] reset_count: std::cell::Cell<usize>,
}

impl TimelineScroll {
    pub fn new() -> Self {
        let list = ListState::new(0, gpui::ListAlignment::Top, px(TIMELINE_OVERDRAW_PX))
            .with_uniform_item_height(px(ROW_HEIGHT_HINT));
        list.set_follow_mode(FollowMode::Tail);
        Self { list, len: 0, rows: Vec::new(), keys: Vec::new(), sigs: Vec::new(), #[cfg(test)] reset_count: std::cell::Cell::new(0) }
    }

    pub fn handle(&self) -> ListState { self.list.clone() }
    pub fn is_following(&self) -> bool { self.list.is_following_tail() }
    pub fn scroll_by(&self, delta_px: f32) { self.list.scroll_by(px(delta_px)); }
    pub fn follow_tail(&self) { self.list.set_follow_mode(FollowMode::Tail); }
    pub fn detach_follow(&self) { self.list.set_follow_mode(FollowMode::Normal); }

    /// Jump so `row` sits at the top of the viewport, leaving follow-tail.
    pub fn jump_to_row(&self, row: usize) {
        if self.len == 0 { return; }
        let target = row.min(self.len - 1);
        self.list.set_follow_mode(FollowMode::Normal);
        self.list.scroll_to(ListOffset { item_ix: target, offset_in_item: px(0.) });
    }

    pub fn reset_session(&mut self) {
        self.reset_items(0);
        self.list.set_follow_mode(FollowMode::Tail);
        self.len = 0;
        self.rows.clear();
        self.keys.clear();
        self.sigs.clear();
    }

    fn reset_items(&self, len: usize) {
        #[cfg(test)] self.reset_count.set(self.reset_count.get() + 1);
        self.list.reset_with_uniform_height(len, px(ROW_HEIGHT_HINT));
    }

    fn reset_bottom(&mut self, rows: &[DisplayRow], keys: Vec<RowKey>, sigs: Vec<u64>) {
        self.reset_items(rows.len());
        self.list.set_follow_mode(FollowMode::Tail);
        self.store(rows, keys, sigs);
    }

    fn store(&mut self, rows: &[DisplayRow], keys: Vec<RowKey>, sigs: Vec<u64>) {
        self.len = rows.len();
        self.rows = rows.to_vec();
        self.keys = keys;
        self.sigs = sigs;
    }

    fn refresh_keys_from(&mut self, state: &ChatState, from: usize) {
        let (keys, sigs) = row_keys_and_sigs(&state.display_rows()[from..], state);
        self.keys.truncate(from);
        self.keys.extend(keys);
        self.sigs.truncate(from);
        self.sigs.extend(sigs);
    }

    fn following_outcome(&self) -> SyncOutcome {
        if self.list.is_following_tail() { SyncOutcome::Following } else { SyncOutcome::Preserved }
    }

    pub fn apply_height_hints(list: &ListState) {
        let _ = list.clone().with_uniform_item_height(px(ROW_HEIGHT_HINT));
    }

    pub fn remeasure_all(&self) {
        let count = self.list.item_count();
        if count > 0 { self.list.remeasure_items(0..count); }
    }

    pub fn remeasure_row(&self, row: usize) -> Option<Range<usize>> {
        let range = (row < self.len).then_some(row..row + 1)?;
        self.list.remeasure_items(range.clone());
        Some(range)
    }

    fn sync_in_place(&mut self, rows: &[DisplayRow]) -> bool {
        if self.len != rows.len() || !self.rows.iter().zip(rows.iter()).all(|(a, b)| same_row_slot(a, b)) {
            return false;
        }
        let mut changed = false;
        for (ix, (old, new)) in self.rows.iter().zip(rows.iter()).enumerate() {
            if row_run_changed(old, new) { self.list.remeasure_items(ix..ix + 1); changed = true; }
        }
        if changed { self.rows = rows.to_vec(); }
        true
    }

    /// Streaming text delta: same row structure only remeasures the tail row.
    pub fn sync_streaming(&mut self, state: &ChatState) -> SyncOutcome {
        let rows = state.display_rows();
        if self.sync_in_place(rows) {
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
        if self.sync_in_place(rows) {
            let from = first_affected_row(rows, state.timeline(), prefix_len);
            if from < rows.len() {
                self.list.remeasure_items(from..rows.len());
                self.refresh_keys_from(state, from);
            }
            return self.following_outcome();
        }
        self.sync_structural(state)
    }

    /// Display-only mutations (busy flip, turn fold, tool-run toggle).
    pub fn sync_general(&mut self, state: &ChatState) -> SyncOutcome {
        let rows = state.display_rows();
        if self.sync_in_place(rows) {
            if !rows.is_empty() { self.refresh_keys_from(state, 0); }
            return self.following_outcome();
        }
        self.sync_structural(state)
    }

    /// Whole-transcript replacement (`set_messages`).
    pub fn sync_replace(&mut self, state: &ChatState) -> SyncOutcome {
        let rows = state.display_rows();
        if rows.is_empty() { self.reset_bottom(rows, Vec::new(), Vec::new()); return SyncOutcome::ResetToBottom; }
        let (keys, sigs) = row_keys_and_sigs(rows, state);
        if self.len == 0 || !rows_related(&self.keys, &keys) {
            self.reset_bottom(rows, keys, sigs);
            return SyncOutcome::ResetToBottom;
        }
        if self.len == rows.len() && self.keys == keys && self.sync_in_place(rows) {
            let from = self.sigs.iter().zip(sigs.iter()).position(|(a, b)| a != b).unwrap_or(rows.len());
            if from < rows.len() { self.list.remeasure_items(from..rows.len()); }
            self.keys = keys;
            self.sigs = sigs;
            return self.following_outcome();
        }
        self.apply_structural(rows, keys, sigs)
    }

    fn sync_structural(&mut self, state: &ChatState) -> SyncOutcome {
        let rows = state.display_rows();
        let (keys, sigs) = row_keys_and_sigs(rows, state);
        self.apply_structural(rows, keys, sigs)
    }

    fn needs_height_hints_after_splice(&self, old_range: &Range<usize>, new_count: usize, anchor: &Anchor) -> bool {
        if new_count <= old_range.len() { return false; }
        let vp_h = self.list.viewport_bounds().size.height;
        if vp_h <= px(0.) { return true; }
        let old_len = self.len;
        if (anchor.following && old_range.start == old_len) || anchor.row >= old_len {
            return px(ROW_HEIGHT_HINT * (new_count + (old_len - old_range.end)) as f32) > vp_h;
        }
        old_range.end <= anchor.row
            || old_range.start.checked_sub(1).is_some_and(|before| self.list.item_is_below_viewport(before) != Some(false))
    }

    fn restore_remapped_anchor(&self, new_keys: &[RowKey], anchor: &Anchor, clamp_max: usize) {
        let (new_row, exact) = remap_row_with_match(&self.keys, new_keys, anchor.row);
        let offset = if exact && anchor.offset.is_finite() { anchor.offset.max(0.0) } else { 0.0 };
        self.list.scroll_to(ListOffset { item_ix: new_row.min(clamp_max), offset_in_item: px(offset) });
    }

    fn apply_structural(&mut self, rows: &[DisplayRow], keys: Vec<RowKey>, sigs: Vec<u64>) -> SyncOutcome {
        let new_len = rows.len();
        if new_len == 0 || self.len == 0 { self.reset_bottom(rows, keys, sigs); return SyncOutcome::ResetToBottom; }
        let anchor = capture(&self.list);
        let old_len = self.len;
        let prefix = self.keys.iter().zip(keys.iter()).take_while(|(a, b)| a == b).count();
        let suffix = self.keys[prefix..].iter().rev().zip(keys[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
        let (old_end, new_end) = (old_len - suffix, new_len - suffix);
        let (old_range, new_count) = (prefix..old_end, new_end - prefix);

        if prefix > 0 || suffix > 0 {
            if !old_range.is_empty() || new_count > 0 {
                let need_hints = self.needs_height_hints_after_splice(&old_range, new_count, &anchor);
                self.list.splice(old_range.clone(), new_count);
                if need_hints { Self::apply_height_hints(&self.list); }
            }
            for ix in 0..prefix {
                if row_run_changed(&self.rows[ix], &rows[ix]) || self.sigs.get(ix) != sigs.get(ix) {
                    self.list.remeasure_items(ix..ix + 1);
                }
            }
            for offset in 0..suffix {
                let (old_ix, new_ix) = (old_end + offset, new_end + offset);
                if row_run_changed(&self.rows[old_ix], &rows[new_ix]) || self.sigs.get(old_ix) != sigs.get(new_ix) {
                    self.list.remeasure_items(new_ix..new_ix + 1);
                }
            }
            if anchor.following {
                if !self.list.is_following_tail() { self.list.set_follow_mode(FollowMode::Tail); }
            } else if old_range.contains(&anchor.row) {
                self.restore_remapped_anchor(&keys, &anchor, new_len.saturating_sub(1));
            }
            self.store(rows, keys, sigs);
            return if anchor.following { SyncOutcome::Following } else { SyncOutcome::Preserved };
        }

        self.reset_items(new_len);
        if anchor.following {
            self.list.set_follow_mode(FollowMode::Tail);
            self.store(rows, keys, sigs);
            return SyncOutcome::Following;
        }
        self.restore_remapped_anchor(&keys, &anchor, new_len);
        self.store(rows, keys, sigs);
        SyncOutcome::Preserved
    }
}

#[cfg(test)]
#[path = "timeline_scroll_tests.rs"]
mod tests;
