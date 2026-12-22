//! The pane tree: everything about split panes that is NOT the DOM.
//!
//! Pure port of `src/renderer/layout.ts`. A pane is a tab group (a leaf holds a
//! list of tabs and names the active one). Every function returns a new tree
//! rather than mutating the one it was handed.
//!
//! JSON compatibility with `workspace.json` is load-bearing: the serialized
//! field names (`kind`, `tabs`, `active`, `dir`, `ratio`, `a`, `b`) are the
//! exact shape the TypeScript renderer wrote.

use serde::{Deserialize, Serialize};
use std::boxed::Box as StdBox;
use std::collections::HashSet;

use crate::utf16::js_trim;

/// The gap between two panes, and the breathing room under the outermost ones,
/// in px. Mirrors `--terminal-pad` in style.css.
pub const PANE_GAP: f64 = 12.0;

/// The breathing room between the pane area's TOP edge and the outermost panes.
pub const TOP_INSET: f64 = 0.0;

/// The strip the OS paints its caption buttons into, at the window's top-right.
pub const CAPTION_RESERVE: f64 = 138.0;

/// The width of the strip the rail collapses to when the sidebar is hidden.
pub const STRIP_W: f64 = 70.0;

/// How tall a pane's own tab bar is, in px. Mirrors `--pane-head-h` in style.css.
pub const PANE_HEAD_H: f64 = 38.0;

/// The gutter between a pane's chrome and its own left edge, in px.
pub const TERMINAL_PAD: f64 = 12.0;

/// The narrowest a pane may be squeezed to by a divider drag.
pub const MIN_PANE: f64 = 140.0;

/// Ratios are clamped to this range, whatever the box: a 0-wide pane is a bug.
const MIN_RATIO: f64 = 0.08;
const MAX_RATIO: f64 = 0.92;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneDir {
    Row,
    Col,
}

/// Which side a new pane is split onto. `center` is a drop gesture handled by
/// `moveTab`, not a split direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitSide {
    Left,
    Right,
    Top,
    Bottom,
}

/// All drop-zone directions including `Center` (which `moveTab` handles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneSide {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

impl PaneSide {
    /// The split direction for a non-center side, `None` for `Center`.
    pub fn split_side(self) -> Option<SplitSide> {
        match self {
            PaneSide::Left => Some(SplitSide::Left),
            PaneSide::Right => Some(SplitSide::Right),
            PaneSide::Top => Some(SplitSide::Top),
            PaneSide::Bottom => Some(SplitSide::Bottom),
            PaneSide::Center => None,
        }
    }
}

/// The persisted pane tree. Field names match `src/shared/types.ts` and the
/// JSON written by the TypeScript renderer byte for byte.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PaneLayout {
    #[serde(rename = "leaf")]
    Leaf { tabs: Vec<String>, active: String },
    #[serde(rename = "split")]
    Split {
        dir: PaneDir,
        #[serde(default = "default_ratio")]
        ratio: f64,
        a: StdBox<PaneLayout>,
        b: StdBox<PaneLayout>,
    },
}

impl PaneLayout {
    pub fn is_leaf(&self) -> bool {
        matches!(self, PaneLayout::Leaf { .. })
    }

    pub fn is_split(&self) -> bool {
        matches!(self, PaneLayout::Split { .. })
    }
}

/// One pane's tab list and active tab (what `siblingPane` returns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    pub tabs: Vec<String>,
    pub active: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Box {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// One pane as drawn: its tab bar, its terminal area, and both boxes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaneBox {
    /// `'a.b.a'` — the path of this leaf through the tree.
    pub path: String,
    /// Every tab in this pane, in creation order.
    pub tabs: Vec<String>,
    /// The tab on screen — the one whose terminal occupies `box`.
    pub active: String,
    /// Where the pane's own tab bar goes.
    pub head: Box,
    /// The terminal area: everything the host element may occupy.
    #[serde(rename = "box")]
    pub r#box: Box,
    /// `head` + `box`: the whole pane, for the focus ring and the drop zones.
    pub pane: Box,
}

/// Where a split's divider sits, as a hit area.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DividerRect {
    pub path: String,
    pub dir: PaneDir,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    /// The box of the split node itself — what a ratio is a fraction OF.
    pub area: Box,
}

/// What `splitAt` answers: the split node at a path.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SplitInfo {
    pub dir: PaneDir,
    pub ratio: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CloseResult {
    pub root: Option<PaneLayout>,
    pub heir: Option<String>,
}

pub fn leaf<I, S>(tabs: I, active: Option<&str>) -> PaneLayout
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let tabs: Vec<String> = tabs.into_iter().map(Into::into).collect();
    let first = tabs.first().cloned().unwrap_or_default();
    let active = match active {
        Some(a) if tabs.iter().any(|t| t == a) => a.to_string(),
        _ => first,
    };
    PaneLayout::Leaf { tabs, active }
}

/// Every pane's own tab bar, in reading order (left/top child first).
fn panes_of(node: Option<&PaneLayout>) -> Vec<Pane> {
    fn walk(node: &PaneLayout, out: &mut Vec<Pane>) {
        match node {
            PaneLayout::Leaf { tabs, active } => out.push(Pane {
                tabs: tabs.clone(),
                active: active.clone(),
            }),
            PaneLayout::Split { a, b, .. } => {
                walk(a, out);
                walk(b, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(node) = node {
        walk(node, &mut out);
    }
    out
}

/// What is ON SCREEN: one terminal per pane, in reading order.
pub fn visible_sessions(node: Option<&PaneLayout>) -> Vec<String> {
    panes_of(node).into_iter().map(|pane| pane.active).collect()
}

/// Every terminal the layout holds, background tabs included, in reading order.
pub fn all_tabs(node: Option<&PaneLayout>) -> Vec<String> {
    panes_of(node)
        .into_iter()
        .flat_map(|pane| pane.tabs)
        .collect()
}

/// True when this terminal is a tab of some pane (visible or not).
pub fn contains_session(node: Option<&PaneLayout>, session_id: &str) -> bool {
    all_tabs(node).iter().any(|id| id == session_id)
}

fn join_path(path: &str, step: &str) -> String {
    if path.is_empty() {
        step.to_string()
    } else {
        format!("{path}.{step}")
    }
}

/// The node at `path` (the empty path is the root), or null when there is none.
fn node_at<'a>(node: &'a PaneLayout, path: &str) -> Option<&'a PaneLayout> {
    let mut current = node;
    if !path.is_empty() {
        for step in path.split('.') {
            match current {
                PaneLayout::Leaf { .. } => return None,
                PaneLayout::Split { a, b, .. } => {
                    current = if step == "a" { a } else { b };
                }
            }
        }
    }
    Some(current)
}

/// The leaf at `path`, or null when it is a split.
fn pane_at<'a>(node: &'a PaneLayout, path: &str) -> Option<&'a PaneLayout> {
    node_at(node, path).filter(|found| found.is_leaf())
}

fn pane_tabs(node: &PaneLayout) -> Option<(&Vec<String>, &String)> {
    match node {
        PaneLayout::Leaf { tabs, active } => Some((tabs, active)),
        _ => None,
    }
}

/// The path of the pane that holds this terminal as a tab, or null.
pub fn pane_path_of(node: Option<&PaneLayout>, session_id: &str) -> Option<String> {
    fn walk(node: &PaneLayout, path: &str, session_id: &str) -> Option<String> {
        match node {
            PaneLayout::Leaf { tabs, .. } => {
                if tabs.iter().any(|id| id == session_id) {
                    Some(path.to_string())
                } else {
                    None
                }
            }
            PaneLayout::Split { a, b, .. } => walk(a, &join_path(path, "a"), session_id)
                .or_else(|| walk(b, &join_path(path, "b"), session_id)),
        }
    }
    node.and_then(|root| walk(root, "", session_id))
}

/// The first pane's active tab — where a new terminal goes when nothing is focused.
pub fn first_visible(node: Option<&PaneLayout>) -> Option<String> {
    panes_of(node).into_iter().next().map(|pane| pane.active)
}

/// Replace the pane that holds `session_id` with `update(cur)`.
fn with_pane<F>(node: &PaneLayout, session_id: &str, update: &F) -> PaneLayout
where
    F: Fn(&Pane) -> Pane,
{
    match node {
        PaneLayout::Leaf { tabs, active } => {
            if !tabs.iter().any(|t| t == session_id) {
                return node.clone();
            }
            let next = update(&Pane {
                tabs: tabs.clone(),
                active: active.clone(),
            });
            if next.tabs.is_empty() {
                return node.clone();
            }
            PaneLayout::Leaf {
                tabs: next.tabs,
                active: next.active,
            }
        }
        PaneLayout::Split { dir, ratio, a, b } => {
            let next_a = with_pane(a, session_id, update);
            let next_b = with_pane(b, session_id, update);
            if next_a == **a && next_b == **b {
                return node.clone();
            }
            PaneLayout::Split {
                dir: *dir,
                ratio: *ratio,
                a: StdBox::new(next_a),
                b: StdBox::new(next_b),
            }
        }
    }
}

/// The pane that would take this pane's space if it went away: its sibling in
/// the tree, or null when the pane IS the window.
pub fn sibling_pane(root: Option<&PaneLayout>, session_id: &str) -> Option<Pane> {
    let root = root?;
    let path = pane_path_of(Some(root), session_id)?;
    if path.is_empty() {
        return None;
    }
    let (parent, step) = match path.rfind('.') {
        Some(cut) => (&path[..cut], &path[cut + 1..]),
        None => ("", path.as_str()),
    };
    let sibling_path = join_path(parent, if step == "a" { "b" } else { "a" });
    let sibling = node_at(root, &sibling_path)?;
    panes_of(Some(sibling)).into_iter().next()
}

/// Put a terminal into a pane as a tab, and show it.
pub fn add_tab(
    root: Option<&PaneLayout>,
    target_session_id: Option<&str>,
    session_id: &str,
) -> Option<PaneLayout> {
    let (detached, _) = detach(root, session_id);
    let Some(detached) = detached else {
        let Some(tree) = root else {
            return Some(leaf([session_id], None));
        };
        let target = target_session_id
            .filter(|id| contains_session(Some(tree), id))
            .map(str::to_string)
            .or_else(|| first_visible(Some(tree)))
            .or_else(|| all_tabs(Some(tree)).into_iter().next());
        let Some(target) = target else {
            return Some(leaf([session_id], None));
        };
        return Some(with_pane(tree, &target, &|pane| {
            let mut tabs = pane.tabs.clone();
            if !tabs.iter().any(|id| id == session_id) {
                tabs.push(session_id.to_string());
            }
            Pane {
                tabs,
                active: session_id.to_string(),
            }
        }));
    };

    let target: Option<String> = match target_session_id {
        Some(id) => Some(id.to_string()),
        None => {
            first_visible(Some(&detached)).or_else(|| all_tabs(Some(&detached)).into_iter().next())
        }
    };
    let Some(target) = target else {
        return Some(leaf([session_id], None));
    };
    Some(with_pane(&detached, &target, &|pane| {
        let mut tabs = pane.tabs.clone();
        tabs.push(session_id.to_string());
        Pane {
            tabs,
            active: session_id.to_string(),
        }
    }))
}

/// Show one of a pane's own tabs.
pub fn activate_tab(root: Option<&PaneLayout>, session_id: &str) -> Option<PaneLayout> {
    let root = root?;
    Some(with_pane(root, session_id, &|pane| Pane {
        tabs: pane.tabs.clone(),
        active: session_id.to_string(),
    }))
}

/// Make a terminal a tab of the right pane, and show it.
pub fn ensure_tab(
    root: Option<&PaneLayout>,
    session_id: &str,
    prev_focus: Option<&str>,
) -> Option<PaneLayout> {
    if contains_session(root, session_id) {
        return activate_tab(root, session_id);
    }
    let target = prev_focus.filter(|focus| *focus != session_id && contains_session(root, focus));
    add_tab(root, target, session_id)
}

/// A new pane beside (or above) an existing one, holding one terminal.
pub fn split_with_tab(
    root: Option<&PaneLayout>,
    target_session_id: &str,
    side: SplitSide,
    session_id: &str,
) -> Option<PaneLayout> {
    let Some(root_ref) = root else {
        return Some(leaf([session_id], None));
    };
    let (detached, _) = detach(Some(root_ref), session_id);
    let Some(detached) = detached else {
        return Some(split_at_(root_ref, target_session_id, side, session_id));
    };
    let updated = with_pane(&detached, target_session_id, &|pane| {
        let tabs: Vec<String> = pane
            .tabs
            .iter()
            .filter(|id| id.as_str() != session_id)
            .cloned()
            .collect();
        let active = if pane.active == session_id {
            pane.tabs
                .iter()
                .find(|id| id.as_str() != session_id)
                .cloned()
                .unwrap_or_default()
        } else {
            pane.active.clone()
        };
        Pane { tabs, active }
    });
    Some(split_at_(&updated, target_session_id, side, session_id))
}

fn split_at_(
    node: &PaneLayout,
    target_session_id: &str,
    side: SplitSide,
    session_id: &str,
) -> PaneLayout {
    match node {
        PaneLayout::Leaf { tabs, .. } => {
            if !tabs.iter().any(|id| id == target_session_id) {
                return node.clone();
            }
            let fresh = leaf([session_id], None);
            let dir = match side {
                SplitSide::Left | SplitSide::Right => PaneDir::Row,
                SplitSide::Top | SplitSide::Bottom => PaneDir::Col,
            };
            let (a, b) = match side {
                SplitSide::Left | SplitSide::Top => (fresh, node.clone()),
                SplitSide::Right | SplitSide::Bottom => (node.clone(), fresh),
            };
            PaneLayout::Split {
                dir,
                ratio: 0.5,
                a: StdBox::new(a),
                b: StdBox::new(b),
            }
        }
        PaneLayout::Split { dir, ratio, a, b } => {
            let next_a = split_at_(a, target_session_id, side, session_id);
            let next_b = split_at_(b, target_session_id, side, session_id);
            if next_a == **a && next_b == **b {
                return node.clone();
            }
            PaneLayout::Split {
                dir: *dir,
                ratio: *ratio,
                a: StdBox::new(next_a),
                b: StdBox::new(next_b),
            }
        }
    }
}

/// Move a terminal into another pane, as a tab of it.
pub fn move_tab(
    root: Option<&PaneLayout>,
    session_id: &str,
    target_session_id: &str,
) -> Option<PaneLayout> {
    let root_ref = root?;
    if session_id == target_session_id {
        return Some(root_ref.clone());
    }
    let target = pane_path_of(Some(root_ref), target_session_id);
    let Some(target) = target else {
        return Some(root_ref.clone());
    };
    let Some(source) = pane_path_of(Some(root_ref), session_id) else {
        return Some(root_ref.clone());
    };
    if source == target {
        return Some(root_ref.clone());
    }
    let _ = target;
    let (detached, _) = detach(Some(root_ref), session_id);
    let Some(detached) = detached else {
        return Some(leaf([session_id], None));
    };
    Some(with_pane(&detached, target_session_id, &|pane| {
        let mut tabs = pane.tabs.clone();
        tabs.push(session_id.to_string());
        Pane {
            tabs,
            active: session_id.to_string(),
        }
    }))
}

/// JavaScript `Array.prototype.splice(index, 0, item)` insertion start.
fn splice_insert<T>(list: &mut Vec<T>, index: isize, item: T) {
    let len = list.len() as isize;
    let start = if index < 0 {
        (len + index).max(0)
    } else {
        index.min(len)
    };
    list.insert(start as usize, item);
}

/// Move a tab to a given position in its own pane's bar.
///
/// `index` is an insertion point into the pane's tabs AS DRAWN — the dragged
/// tab still among them. Lifting the tab out first shifts a later index down by
/// one.
pub fn reorder_tab(
    root: Option<&PaneLayout>,
    session_id: &str,
    index: isize,
) -> Option<PaneLayout> {
    let root_ref = root?;
    let Some(path) = pane_path_of(Some(root_ref), session_id) else {
        return Some(root_ref.clone());
    };
    let Some(pane) = pane_at(root_ref, &path) else {
        return Some(root_ref.clone());
    };
    let Some((pane_tabs, pane_active)) = pane_tabs(pane) else {
        return Some(root_ref.clone());
    };
    let from = pane_tabs
        .iter()
        .position(|id| id == session_id)
        .unwrap_or(0) as isize;
    let mut tabs: Vec<String> = pane_tabs
        .iter()
        .filter(|id| id.as_str() != session_id)
        .cloned()
        .collect();
    let at = if index > from { index - 1 } else { index };
    splice_insert(&mut tabs, at, session_id.to_string());
    if tabs == *pane_tabs {
        return Some(root_ref.clone());
    }
    Some(with_pane(root_ref, session_id, &|_| Pane {
        tabs: tabs.clone(),
        active: pane_active.clone(),
    }))
}

/// Take one tab out of the tree.
pub fn close_tab(root: Option<&PaneLayout>, session_id: &str) -> CloseResult {
    let Some(root_ref) = root else {
        return CloseResult {
            root: None,
            heir: None,
        };
    };
    let Some(path) = pane_path_of(Some(root_ref), session_id) else {
        return CloseResult {
            root: Some(root_ref.clone()),
            heir: None,
        };
    };
    let Some(pane) = pane_at(root_ref, &path) else {
        return CloseResult {
            root: Some(root_ref.clone()),
            heir: None,
        };
    };
    let Some((pane_tabs, pane_active)) = pane_tabs(pane) else {
        return CloseResult {
            root: Some(root_ref.clone()),
            heir: None,
        };
    };

    let remaining: Vec<String> = pane_tabs
        .iter()
        .filter(|id| id.as_str() != session_id)
        .cloned()
        .collect();
    if !remaining.is_empty() {
        let next = if pane_active == session_id {
            let index = pane_tabs
                .iter()
                .position(|id| id == session_id)
                .unwrap_or(0);
            let at = index.min(remaining.len() - 1);
            remaining.get(at).cloned()
        } else {
            None
        };
        let activated = with_pane(root_ref, session_id, &|_| Pane {
            tabs: remaining.clone(),
            active: next.clone().unwrap_or_else(|| pane_active.clone()),
        });
        return CloseResult {
            root: Some(activated),
            heir: next,
        };
    }

    let removed = remove_pane(root_ref, &path);
    CloseResult {
        root: removed.0,
        heir: removed.1,
    }
}

fn default_ratio() -> f64 {
    0.5
}
fn clamp_ratio(ratio: f64) -> f64 {
    if !ratio.is_finite() {
        return 0.5;
    }
    ratio.clamp(MIN_RATIO, MAX_RATIO)
}

/// `Number(value)` for the few value kinds a hand-edited `workspace.json` can
/// carry in a `ratio` field.
fn js_number(value: Option<&serde_json::Value>) -> f64 {
    use serde_json::Value;
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(true)) => 1.0,
        Some(Value::Bool(false)) => 0.0,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => js_string_to_number(s),
        Some(Value::Array(items)) => match items.len() {
            0 => 0.0,
            1 => js_number(Some(&items[0])),
            _ => f64::NAN,
        },
        Some(Value::Object(_)) => f64::NAN,
    }
}

fn js_string_to_number(raw: &str) -> f64 {
    let text = js_trim(raw);
    if text.is_empty() {
        return 0.0;
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return u128::from_str_radix(hex, 16)
            .map(|v| v as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(bin) = text.strip_prefix("0b").or_else(|| text.strip_prefix("0B")) {
        return u128::from_str_radix(bin, 2)
            .map(|v| v as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(oct) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
        return u128::from_str_radix(oct, 8)
            .map(|v| v as f64)
            .unwrap_or(f64::NAN);
    }
    // Rust's f64 parser accepts "inf"/"infinity"/"nan"; JS Number() does not
    // (except the exact spellings above). Reject any stray ASCII letter other
    // than the exponent marker before delegating.
    if text
        .chars()
        .any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E')
    {
        return f64::NAN;
    }
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// Drop every pane and tab whose session is gone, and make the tree drawable.
///
/// Handles the old `{kind:'leaf', sessionId}` shape, duplicate session ids,
/// dead sessions, active tabs not in the list and junk values.
pub fn normalize(node: &serde_json::Value, is_alive: impl Fn(&str) -> bool) -> Option<PaneLayout> {
    fn walk(
        n: Option<&serde_json::Value>,
        is_alive: &impl Fn(&str) -> bool,
        seen: &mut HashSet<String>,
    ) -> Option<PaneLayout> {
        use serde_json::Value;
        let Some(Value::Object(map)) = n else {
            return None;
        };
        let kind = map.get("kind").and_then(Value::as_str);
        if kind == Some("leaf") {
            let list: Vec<String> = match map.get("tabs").and_then(Value::as_array) {
                Some(arr) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect(),
                None => match map.get("sessionId").and_then(Value::as_str) {
                    Some(id) => vec![id.to_string()],
                    None => Vec::new(),
                },
            };
            let mut tabs = Vec::new();
            for id in list {
                if id.is_empty() || !is_alive(&id) || seen.contains(&id) {
                    continue;
                }
                seen.insert(id.clone());
                tabs.push(id);
            }
            if tabs.is_empty() {
                return None;
            }
            let active = map
                .get("active")
                .and_then(Value::as_str)
                .filter(|a| tabs.iter().any(|t| t == a))
                .map(str::to_string)
                .unwrap_or_else(|| tabs[0].clone());
            return Some(PaneLayout::Leaf { tabs, active });
        }
        if kind == Some("split") {
            let dir = match map.get("dir").and_then(Value::as_str) {
                Some("row") => PaneDir::Row,
                Some("col") => PaneDir::Col,
                _ => return None,
            };
            let a = walk(map.get("a"), is_alive, seen);
            let b = walk(map.get("b"), is_alive, seen);
            let a = match a {
                Some(a) => a,
                None => return b,
            };
            let b = match b {
                Some(b) => b,
                None => return Some(a),
            };
            return Some(PaneLayout::Split {
                dir,
                ratio: clamp_ratio(js_number(map.get("ratio"))),
                a: StdBox::new(a),
                b: StdBox::new(b),
            });
        }
        None
    }

    let mut seen = HashSet::new();
    walk(Some(node), &is_alive, &mut seen)
}

/// Parse persisted JSON text and normalize it. Invalid JSON is `None`.
pub fn normalize_json(text: &str, is_alive: impl Fn(&str) -> bool) -> Option<PaneLayout> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    normalize(&value, is_alive)
}

/// Set one split's ratio, addressed by the path `dividers` handed out.
pub fn set_ratio(root: Option<&PaneLayout>, path: &str, ratio: f64) -> Option<PaneLayout> {
    let root = root?;
    if path.is_empty() {
        return Some(match root {
            PaneLayout::Leaf { .. } => root.clone(),
            PaneLayout::Split { dir, a, b, .. } => PaneLayout::Split {
                dir: *dir,
                ratio: clamp_ratio(ratio),
                a: a.clone(),
                b: b.clone(),
            },
        });
    }
    let PaneLayout::Split {
        dir,
        ratio: old,
        a,
        b,
    } = root
    else {
        return Some(root.clone());
    };
    let (head, tail) = match path.find('.') {
        Some(cut) => (&path[..cut], &path[cut + 1..]),
        None => (path, ""),
    };
    match head {
        "a" => {
            let next = set_ratio(Some(a), tail, ratio);
            if next.as_ref() == Some(a.as_ref()) {
                return Some(root.clone());
            }
            Some(PaneLayout::Split {
                dir: *dir,
                ratio: *old,
                a: StdBox::new(next.unwrap_or_else(|| a.as_ref().clone())),
                b: b.clone(),
            })
        }
        "b" => {
            let next = set_ratio(Some(b), tail, ratio);
            if next.as_ref() == Some(b.as_ref()) {
                return Some(root.clone());
            }
            Some(PaneLayout::Split {
                dir: *dir,
                ratio: *old,
                a: a.clone(),
                b: StdBox::new(next.unwrap_or_else(|| b.as_ref().clone())),
            })
        }
        _ => Some(root.clone()),
    }
}

/// The split node at `path`, or null when there is no split there.
///
/// The EMPTY path is a real answer: the outermost split is addressed by `''`.
pub fn split_at(root: Option<&PaneLayout>, path: &str) -> Option<SplitInfo> {
    let mut node = root?;
    if !path.is_empty() {
        for step in path.split('.') {
            match node {
                PaneLayout::Leaf { .. } => return None,
                PaneLayout::Split { a, b, .. } => {
                    node = if step == "a" { a } else { b };
                }
            }
        }
    }
    match node {
        PaneLayout::Split { dir, ratio, .. } => Some(SplitInfo {
            dir: *dir,
            ratio: *ratio,
        }),
        PaneLayout::Leaf { .. } => None,
    }
}

/// The box the outermost panes are laid out in: the pane area, less the one
/// inset that is left (the bottom keeps its gap as the window resize border).
pub fn outer_box(box_: Box) -> Box {
    Box {
        x: box_.x,
        y: box_.y + TOP_INSET,
        w: box_.w,
        h: (box_.h - TOP_INSET - PANE_GAP).max(0.0),
    }
}

/// Where every pane sits inside `box`, its tab bar included.
pub fn panes(root: Option<&PaneLayout>, box_: Box) -> Vec<PaneBox> {
    fn collect(node: &PaneLayout, box_: Box, path: &str, out: &mut Vec<PaneBox>) {
        match node {
            PaneLayout::Leaf { tabs, active } => {
                // A box too short for a tab bar gives all of it to the terminal.
                let head_h = if box_.h >= PANE_HEAD_H + 40.0 {
                    PANE_HEAD_H
                } else {
                    0.0
                };
                out.push(PaneBox {
                    path: path.to_string(),
                    tabs: tabs.clone(),
                    active: active.clone(),
                    head: Box {
                        x: box_.x,
                        y: box_.y,
                        w: box_.w,
                        h: head_h,
                    },
                    r#box: Box {
                        x: box_.x,
                        y: box_.y + head_h,
                        w: box_.w,
                        h: (box_.h - head_h).max(0.0),
                    },
                    pane: box_,
                });
            }
            PaneLayout::Split { dir, ratio, a, b } => {
                let t = clamp_ratio(*ratio);
                match dir {
                    PaneDir::Row => {
                        let at = box_.x + box_.w * t;
                        collect(
                            a,
                            Box {
                                x: box_.x,
                                y: box_.y,
                                w: (at - box_.x - PANE_GAP / 2.0).max(0.0),
                                h: box_.h,
                            },
                            &join_path(path, "a"),
                            out,
                        );
                        let x = at + PANE_GAP / 2.0;
                        collect(
                            b,
                            Box {
                                x,
                                y: box_.y,
                                w: (box_.x + box_.w - x).max(0.0),
                                h: box_.h,
                            },
                            &join_path(path, "b"),
                            out,
                        );
                    }
                    PaneDir::Col => {
                        let at = box_.y + box_.h * t;
                        collect(
                            a,
                            Box {
                                x: box_.x,
                                y: box_.y,
                                w: box_.w,
                                h: (at - box_.y - PANE_GAP / 2.0).max(0.0),
                            },
                            &join_path(path, "a"),
                            out,
                        );
                        let y = at + PANE_GAP / 2.0;
                        collect(
                            b,
                            Box {
                                x: box_.x,
                                y,
                                w: box_.w,
                                h: (box_.y + box_.h - y).max(0.0),
                            },
                            &join_path(path, "b"),
                            out,
                        );
                    }
                }
            }
        }
    }

    let Some(root) = root else {
        return Vec::new();
    };
    if box_.w <= 0.0 || box_.h <= 0.0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    collect(root, outer_box(box_), "", &mut out);
    out
}

/// The draggable divider of every split, as a hit area centred on the boundary.
pub fn divider_rects(root: Option<&PaneLayout>, box_: Box) -> Vec<DividerRect> {
    fn walk(node: &PaneLayout, box_: Box, path: &str, out: &mut Vec<DividerRect>) {
        let PaneLayout::Split { dir, ratio, a, b } = node else {
            return;
        };
        let t = clamp_ratio(*ratio);
        match dir {
            PaneDir::Row => {
                let at = box_.x + box_.w * t;
                out.push(DividerRect {
                    path: path.to_string(),
                    dir: PaneDir::Row,
                    x: at - PANE_GAP / 2.0,
                    y: box_.y,
                    w: PANE_GAP,
                    h: box_.h,
                    area: box_,
                });
                walk(
                    a,
                    Box {
                        x: box_.x,
                        y: box_.y,
                        w: (at - box_.x - PANE_GAP / 2.0).max(0.0),
                        h: box_.h,
                    },
                    &join_path(path, "a"),
                    out,
                );
                let x = at + PANE_GAP / 2.0;
                walk(
                    b,
                    Box {
                        x,
                        y: box_.y,
                        w: (box_.x + box_.w - x).max(0.0),
                        h: box_.h,
                    },
                    &join_path(path, "b"),
                    out,
                );
            }
            PaneDir::Col => {
                let at = box_.y + box_.h * t;
                out.push(DividerRect {
                    path: path.to_string(),
                    dir: PaneDir::Col,
                    x: box_.x,
                    y: at - PANE_GAP / 2.0,
                    w: box_.w,
                    h: PANE_GAP,
                    area: box_,
                });
                walk(
                    a,
                    Box {
                        x: box_.x,
                        y: box_.y,
                        w: box_.w,
                        h: (at - box_.y - PANE_GAP / 2.0).max(0.0),
                    },
                    &join_path(path, "a"),
                    out,
                );
                let y = at + PANE_GAP / 2.0;
                walk(
                    b,
                    Box {
                        x: box_.x,
                        y,
                        w: box_.w,
                        h: (box_.y + box_.h - y).max(0.0),
                    },
                    &join_path(path, "b"),
                    out,
                );
            }
        }
    }

    let Some(root) = root else {
        return Vec::new();
    };
    if box_.w <= 0.0 || box_.h <= 0.0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    walk(root, outer_box(box_), "", &mut out);
    out
}

/// Drop every tab in `ids` from the tree, wherever it happens to be.
pub fn remove_sessions(root: Option<&PaneLayout>, ids: &HashSet<String>) -> Option<PaneLayout> {
    let root = root?;
    let mut out = Some(root.clone());
    for id in ids {
        out = detach(out.as_ref(), id).0;
    }
    out
}

/// The part of a tree one project can call its own.
pub fn project_layout(root: Option<&PaneLayout>, mine: &HashSet<String>) -> Option<PaneLayout> {
    let root = root?;
    let drop: HashSet<String> = all_tabs(Some(root))
        .into_iter()
        .filter(|id| !mine.contains(id))
        .collect();
    if drop.is_empty() {
        return Some(root.clone());
    }
    remove_sessions(Some(root), &drop)
}

/// Take a session out of whichever pane holds it.
fn detach(root: Option<&PaneLayout>, session_id: &str) -> (Option<PaneLayout>, Option<String>) {
    let Some(root_ref) = root else {
        return (None, None);
    };
    let Some(path) = pane_path_of(Some(root_ref), session_id) else {
        return (Some(root_ref.clone()), None);
    };
    let Some(pane) = pane_at(root_ref, &path) else {
        return (Some(root_ref.clone()), None);
    };
    let Some((pane_tabs, pane_active)) = pane_tabs(pane) else {
        return (Some(root_ref.clone()), None);
    };
    let remaining: Vec<String> = pane_tabs
        .iter()
        .filter(|id| id.as_str() != session_id)
        .cloned()
        .collect();
    if remaining.is_empty() {
        return (remove_pane(root_ref, &path).0, Some(path));
    }
    let next_active = if pane_active == session_id {
        let index = pane_tabs
            .iter()
            .position(|id| id == session_id)
            .unwrap_or(0);
        let at = index.min(remaining.len() - 1);
        remaining
            .get(at)
            .cloned()
            .or_else(|| remaining.first().cloned())
    } else {
        Some(pane_active.clone())
    };
    let active = next_active.unwrap_or_else(|| remaining[0].clone());
    let updated = with_pane(root_ref, session_id, &|_| Pane {
        tabs: remaining.clone(),
        active: active.clone(),
    });
    (Some(updated), Some(path))
}

/// Remove an (empty) leaf, letting its sibling take the space.
fn remove_pane(root: &PaneLayout, path: &str) -> (Option<PaneLayout>, Option<String>) {
    if path.is_empty() {
        return (None, None);
    }
    let PaneLayout::Split { dir, ratio, a, b } = root else {
        return (Some(root.clone()), None);
    };
    let (head, tail) = match path.find('.') {
        Some(cut) => (&path[..cut], &path[cut + 1..]),
        None => (path, ""),
    };
    let (child, sibling) = if head == "a" { (a, b) } else { (b, a) };
    let inner = remove_pane(child, tail);
    match inner.0 {
        None => {
            let heir = inner.1.or_else(|| first_visible(Some(sibling)));
            (Some(sibling.as_ref().clone()), heir)
        }
        Some(new_child) => {
            let heir = inner.1.or_else(|| first_visible(Some(sibling)));
            let updated = if head == "a" {
                PaneLayout::Split {
                    dir: *dir,
                    ratio: *ratio,
                    a: StdBox::new(new_child),
                    b: sibling.clone(),
                }
            } else {
                PaneLayout::Split {
                    dir: *dir,
                    ratio: *ratio,
                    a: sibling.clone(),
                    b: StdBox::new(new_child),
                }
            };
            (Some(updated), heir)
        }
    }
}
