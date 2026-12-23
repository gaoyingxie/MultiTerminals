//! Where a dragged thing would land in a list — and which list.
//!
//! Pure port of `src/renderer/reorder.ts`: workspace bands, sidebar project
//! blocks, pane tab chips, and the flat reorder rule all three share.

use serde::{Deserialize, Serialize};

use crate::layout::Box;

/// One project block as it is DRAWN, in viewport coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectBlock {
    pub id: String,
    pub top: f64,
    pub bottom: f64,
}

/// One workspace band as it is DRAWN, in viewport coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceBox {
    pub id: String,
    pub top: f64,
    pub bottom: f64,
    pub collapsed: bool,
    /// Number of projects the band holds, taken from the MODEL rather than DOM.
    pub count: i64,
}

/// A point in viewport coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// Where the dragged block goes, and where to draw the marker that says so.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Insertion {
    /// The index in the list AS DRAWN (the dragged block still in it) to insert
    /// before, `0..=blocks.len()`.
    pub index: usize,
    /// Viewport y the marker line is drawn at.
    pub y: f64,
}

/// One tab chip as it is DRAWN, in viewport coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabChip {
    pub id: String,
    pub left: f64,
    pub right: f64,
}

/// Where a dragged tab chip goes, and where to draw the line that says so.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TabInsertion {
    /// The index in the pane's tabs AS DRAWN to insert before.
    pub index: usize,
    /// Viewport x the marker line is drawn at.
    pub x: f64,
}

fn inside_world(point: Point, world: &Box) -> bool {
    !(point.x < world.x
        || point.x > world.x + world.w
        || point.y < world.y
        || point.y > world.y + world.h)
}

/// Which workspace a point belongs to, or `None` when it is outside `world`.
///
/// Containment first, nearest band second; ties go to the UPPER band (strict
/// `<` when comparing gaps).
pub fn workspace_at<'a>(
    boxes: &'a [WorkspaceBox],
    point: Point,
    world: &Box,
) -> Option<&'a WorkspaceBox> {
    if !inside_world(point, world) {
        return None;
    }
    if boxes.is_empty() {
        return None;
    }

    let mut nearest: Option<&WorkspaceBox> = None;
    let mut distance = f64::INFINITY;
    for box_ in boxes {
        if point.y >= box_.top && point.y <= box_.bottom {
            return Some(box_);
        }
        let gap = if point.y < box_.top {
            box_.top - point.y
        } else {
            point.y - box_.bottom
        };
        if gap < distance {
            distance = gap;
            nearest = Some(box_);
        }
    }
    nearest
}

fn marker_y(blocks: &[ProjectBlock], index: usize) -> f64 {
    if index == 0 {
        return blocks[0].top;
    }
    if index >= blocks.len() {
        return blocks[blocks.len() - 1].bottom;
    }
    (blocks[index - 1].bottom + blocks[index].top) / 2.0
}

/// The insertion a drop at `point` would make, or `None` when it would do nothing.
///
/// `foreign` is true when the dragged block belongs to ANOTHER workspace's
/// project list: `block_for(draggedId)` is absent from `blocks` and every
/// insertion is a real move, index 0 included.
pub fn insertion_for(
    blocks: &[ProjectBlock],
    dragged_id: &str,
    point: Point,
    world: &Box,
    foreign: bool,
) -> Option<Insertion> {
    if !inside_world(point, world) {
        return None;
    }
    if blocks.is_empty() {
        return None;
    }

    let from = blocks.iter().position(|b| b.id == dragged_id);
    if from.is_none() && !foreign {
        return None;
    }

    let mut index = 0usize;
    for block in blocks {
        if (block.top + block.bottom) / 2.0 < point.y {
            index += 1;
        }
    }

    if let Some(from) = from {
        if index == from || index == from + 1 {
            return None;
        }
    }

    Some(Insertion {
        index,
        y: marker_y(blocks, index),
    })
}

fn marker_x(chips: &[TabChip], index: usize) -> f64 {
    if index == 0 {
        return chips[0].left;
    }
    if index >= chips.len() {
        return chips[chips.len() - 1].right;
    }
    (chips[index - 1].right + chips[index].left) / 2.0
}

/// The insertion a chip dropped at `x` would make, or `None` when it would do nothing.
pub fn tab_insertion_for(chips: &[TabChip], dragged_id: &str, x: f64) -> Option<TabInsertion> {
    if chips.is_empty() {
        return None;
    }
    let from = chips.iter().position(|chip| chip.id == dragged_id)?;

    let mut index = 0usize;
    for chip in chips {
        if (chip.left + chip.right) / 2.0 < x {
            index += 1;
        }
    }

    if index == from || index == from + 1 {
        return None;
    }

    Some(TabInsertion {
        index,
        x: marker_x(chips, index),
    })
}

/// The list order after a drop, as a permutation of the indexes it came in as.
///
/// `to` is the insertion index measured against the list AS DRAWN (the moved
/// item still in it). Lifting the item out first is what shifts a later index
/// down by one. Negative `to` follows JavaScript `splice` semantics.
///
/// The input slice is never mutated.
pub fn reorder<T: Clone>(items: &[T], from: usize, to: isize) -> Vec<T> {
    if from >= items.len() {
        return items.to_vec();
    }
    let mut next = items.to_vec();
    let moved = next.remove(from);
    let insert_at = if to > from as isize { to - 1 } else { to };
    let len = next.len() as isize;
    let start = if insert_at < 0 {
        (len + insert_at).max(0)
    } else {
        insert_at.min(len)
    };
    next.insert(start as usize, moved);
    next
}
