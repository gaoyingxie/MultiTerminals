//! Deterministic DAG flowchart layout, ported from
//! `src/plugins/workflows/flowchart.ts` (the layout half).

use std::collections::{HashMap, HashSet};

use mt_plugin_workflows::types::{WorkflowBounceMode, WorkflowStepKind, WorkflowStepSpec};

use crate::model::compute_pipeline_columns;

pub const MIN_ZOOM: f32 = 0.5;
pub const MAX_ZOOM: f32 = 2.2;
pub const DRAG_THRESHOLD_PX: f32 = 5.0;

/// Clamp and round zoom exactly like the TS `clampZoom`.
pub fn clamp_zoom(z: f32) -> f32 {
    let rounded = (z * 1000.0).round() / 1000.0;
    rounded.clamp(MIN_ZOOM, MAX_ZOOM)
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowchartNodeLayout {
    pub step: WorkflowStepSpec,
    pub col: usize,
    pub row: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowchartStageGroup {
    pub col: usize,
    pub label: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub step_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowchartEdge {
    pub id: String,
    pub from_id: String,
    pub to_id: String,
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowchartBounceArc {
    pub id: String,
    pub from_id: String,
    pub target_ids: Vec<String>,
    pub mode: WorkflowBounceMode,
    pub max_bounces: u32,
    pub path: String,
    pub label: String,
    pub label_x: f64,
    pub label_y: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowchartLayout {
    pub width: f64,
    pub height: f64,
    pub nodes: Vec<FlowchartNodeLayout>,
    pub groups: Vec<FlowchartStageGroup>,
    pub edges: Vec<FlowchartEdge>,
    pub bounce_arcs: Vec<FlowchartBounceArc>,
}

/// Tight world-space bounding box of actual painted DAG elements (nodes,
/// parallel stage groups, and bounce arcs with their pill labels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentBounds {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
}

impl ContentBounds {
    pub fn width(self) -> f32 {
        (self.max_x - self.min_x).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.max_y - self.min_y).max(0.0)
    }
}

impl FlowchartLayout {
    /// Compute the actual bounding box of all visible nodes, parallel stage
    /// groups, and bounce-back arcs (excluding outer canvas padding) so fit
    /// and vertical centering frame the real DAG rather than empty margin.
    pub fn content_bounds(&self) -> Option<ContentBounds> {
        if self.nodes.is_empty() {
            return None;
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for node in &self.nodes {
            min_x = min_x.min(node.x);
            min_y = min_y.min(node.y);
            max_x = max_x.max(node.x + node.width);
            max_y = max_y.max(node.y + node.height);
        }
        for group in &self.groups {
            min_x = min_x.min(group.x);
            min_y = min_y.min(group.y);
            max_x = max_x.max(group.x + group.width);
            max_y = max_y.max(group.y + group.height);
        }
        for arc in &self.bounce_arcs {
            min_y = min_y.min(arc.label_y - 12.0);
            max_y = max_y.max(arc.label_y + 14.0);
            min_x = min_x.min(arc.label_x - 80.0);
            max_x = max_x.max(arc.label_x + 80.0);
        }
        if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
            return None;
        }
        Some(ContentBounds {
            min_x: min_x as f32,
            min_y: min_y as f32,
            max_x: max_x as f32,
            max_y: max_y as f32,
        })
    }
}

/// Commands emitted by [`compute_flowchart_layout`] path strings. The GPUI
/// canvas paints these directly instead of re-deriving control points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCmd {
    MoveTo(f64, f64),
    LineTo(f64, f64),
    /// `(ctrl_x, ctrl_y, to_x, to_y)`
    QuadTo(f64, f64, f64, f64),
    /// `(c1_x, c1_y, c2_x, c2_y, to_x, to_y)`
    CubicTo(f64, f64, f64, f64, f64, f64),
}

/// Parse the absolute M/L/Q/C path strings emitted by the layout. Kept small and
/// forgiving: unknown commands are ignored rather than panicking.
pub fn parse_path(path: &str) -> Vec<PathCmd> {
    let tokens: Vec<&str> = path
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|token| !token.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut cmd: Option<char> = None;
    let mut nums: Vec<f64> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let token = tokens[i];
        if token.len() == 1 && token.chars().all(|c| c.is_ascii_alphabetic()) {
            cmd = token.chars().next();
            nums.clear();
            i += 1;
            continue;
        }
        if let Ok(value) = token.parse::<f64>() {
            nums.push(value);
            i += 1;
            let need = match cmd {
                Some('M') | Some('L') => 2,
                Some('Q') => 4,
                Some('C') => 6,
                _ => {
                    nums.clear();
                    continue;
                }
            };
            if nums.len() == need {
                match cmd {
                    Some('M') => out.push(PathCmd::MoveTo(nums[0], nums[1])),
                    Some('L') => out.push(PathCmd::LineTo(nums[0], nums[1])),
                    Some('Q') => out.push(PathCmd::QuadTo(nums[0], nums[1], nums[2], nums[3])),
                    Some('C') => out.push(PathCmd::CubicTo(
                        nums[0], nums[1], nums[2], nums[3], nums[4], nums[5],
                    )),
                    _ => {}
                }
                nums.clear();
            }
        } else {
            i += 1;
        }
    }
    out
}

fn round_js(value: f64) -> f64 {
    (value + 0.5).floor()
}

fn fmt_num(value: f64) -> String {
    if value.is_finite() && value == value.trunc() && value.abs() < 9e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// Compute deterministic 2D coordinates for the workflow DAG flowchart:
/// - Left-to-right topological stages, vertically centered around the tallest stage
/// - Dashed parallel group boxes around multi-step stages
/// - Smooth cubic Bézier dependency connectors
/// - Bottom return arcs for review bounce-back targets
pub fn compute_flowchart_layout(steps: &[WorkflowStepSpec], compact: bool) -> FlowchartLayout {
    let columns = compute_pipeline_columns(steps);
    if columns.is_empty() {
        return FlowchartLayout {
            width: 0.0,
            height: 0.0,
            nodes: Vec::new(),
            groups: Vec::new(),
            edges: Vec::new(),
            bounce_arcs: Vec::new(),
        };
    }

    let pad_x = if compact { 16.0 } else { 20.0 };
    let pad_top = if compact { 14.0 } else { 18.0 };
    let col_gap = if compact { 44.0 } else { 56.0 };
    let row_gap = if compact { 10.0 } else { 14.0 };
    let group_pad_x = if compact { 10.0 } else { 12.0 };
    let group_pad_top = if compact { 24.0 } else { 28.0 };
    let group_pad_bottom = if compact { 10.0 } else { 12.0 };

    let node_size = |step: &WorkflowStepSpec| -> (f64, f64) {
        match step.kind {
            WorkflowStepKind::Gate => {
                if compact {
                    (148.0, 58.0)
                } else {
                    (168.0, 74.0)
                }
            }
            WorkflowStepKind::Signoff => {
                if compact {
                    (160.0, 64.0)
                } else {
                    (184.0, 86.0)
                }
            }
            WorkflowStepKind::Agent => {
                if compact {
                    (184.0, 66.0)
                } else {
                    (214.0, 92.0)
                }
            }
        }
    };

    struct ColumnMetrics {
        is_parallel: bool,
        max_node_w: f64,
        total_w: f64,
        total_h: f64,
        sizes: Vec<(f64, f64)>,
    }

    let col_metrics: Vec<ColumnMetrics> = columns
        .iter()
        .map(|col_steps| {
            let is_parallel = col_steps.len() > 1;
            let mut max_node_w: f64 = 0.0;
            let mut stack_h: f64 = 0.0;
            let sizes: Vec<(f64, f64)> = col_steps
                .iter()
                .map(|step| {
                    let sz = node_size(step);
                    max_node_w = max_node_w.max(sz.0);
                    sz
                })
                .collect();
            for (idx, sz) in sizes.iter().enumerate() {
                stack_h += sz.1;
                if idx > 0 {
                    stack_h += row_gap;
                }
            }
            let total_w = if is_parallel {
                max_node_w + group_pad_x * 2.0
            } else {
                max_node_w
            };
            let total_h = if is_parallel {
                stack_h + group_pad_top + group_pad_bottom
            } else {
                stack_h
            };
            ColumnMetrics {
                is_parallel,
                max_node_w,
                total_w,
                total_h,
                sizes,
            }
        })
        .collect();

    let max_col_height = col_metrics
        .iter()
        .fold(0.0_f64, |m, c| m.max(c.total_h));
    let center_y = pad_top + max_col_height / 2.0;

    let mut nodes: Vec<FlowchartNodeLayout> = Vec::new();
    let mut node_by_id: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<FlowchartStageGroup> = Vec::new();
    let mut group_by_col: HashMap<usize, usize> = HashMap::new();

    let mut cursor_x = pad_x;
    for (col_idx, col_steps) in columns.iter().enumerate() {
        let metrics = &col_metrics[col_idx];
        let col_top = round_js(center_y - metrics.total_h / 2.0);

        if metrics.is_parallel {
            let group = FlowchartStageGroup {
                col: col_idx,
                label: format!("Parallel · {} agents", col_steps.len()),
                x: cursor_x,
                y: col_top,
                width: metrics.total_w,
                height: metrics.total_h,
                step_ids: col_steps.iter().map(|s| s.id.clone()).collect(),
            };
            groups.push(group);
            group_by_col.insert(col_idx, groups.len() - 1);
        }

        let mut cursor_y = if metrics.is_parallel {
            col_top + group_pad_top
        } else {
            col_top
        };
        for (row_idx, step) in col_steps.iter().enumerate() {
            let sz = metrics.sizes[row_idx];
            let node_x = round_js(
                cursor_x
                    + if metrics.is_parallel { group_pad_x } else { 0.0 }
                    + (metrics.max_node_w - sz.0) / 2.0,
            );
            let layout_node = FlowchartNodeLayout {
                step: step.clone(),
                col: col_idx,
                row: row_idx,
                x: node_x,
                y: round_js(cursor_y),
                width: sz.0,
                height: sz.1,
            };
            let node_idx = nodes.len();
            nodes.push(layout_node);
            node_by_id.insert(step.id.clone(), node_idx);
            cursor_y += sz.1 + row_gap;
        }

        cursor_x += metrics.total_w + col_gap;
    }

    let content_right = cursor_x - col_gap;
    let content_bottom = pad_top + max_col_height;

    // Forward dependency edges (cubic Bézier curves).
    let mut edges: Vec<FlowchartEdge> = Vec::new();
    for node in &nodes {
        for dep_id in &node.step.deps {
            let Some(&from_idx) = node_by_id.get(dep_id.as_str()) else {
                continue;
            };
            let from = &nodes[from_idx];
            let x1 = from.x + from.width;
            let y1 = round_js(from.y + from.height / 2.0);
            let x2 = node.x;
            let y2 = round_js(node.y + node.height / 2.0);
            let span = 24.0_f64.max(x2 - x1);
            let path = if (node.col as f64 - from.col as f64) > 1.0 && (y2 - y1).abs() < 12.0 {
                // Long horizontal jump across intermediate stage: lift gently over middle nodes.
                let lift = 26.0_f64.max(max_col_height * 0.28);
                let cy = 8.0_f64.max(y1 - lift);
                let c1x = x1 + span * 0.25;
                let c2x = x2 - span * 0.25;
                format!(
                    "M {} {} C {} {}, {} {}, {} {}",
                    fmt_num(x1),
                    fmt_num(y1),
                    fmt_num(round_js(c1x)),
                    fmt_num(round_js(cy)),
                    fmt_num(round_js(c2x)),
                    fmt_num(round_js(cy)),
                    fmt_num(x2),
                    fmt_num(y2)
                )
            } else {
                let dx = round_js(span * 0.48);
                format!(
                    "M {} {} C {} {}, {} {}, {} {}",
                    fmt_num(x1),
                    fmt_num(y1),
                    fmt_num(x1 + dx),
                    fmt_num(y1),
                    fmt_num(x2 - dx),
                    fmt_num(y2),
                    fmt_num(x2),
                    fmt_num(y2)
                )
            };
            edges.push(FlowchartEdge {
                id: format!("{dep_id}->{}", node.step.id),
                from_id: dep_id.clone(),
                to_id: node.step.id.clone(),
                x1,
                y1,
                x2,
                y2,
                path,
            });
        }
    }

    // Bounce-back arcs from reviewer steps back to their bounce target(s).
    let mut bounce_arcs: Vec<FlowchartBounceArc> = Vec::new();
    let mut max_arc_bottom = content_bottom;
    let arc_step_y = if compact { 28.0 } else { 34.0 };

    for node in &nodes {
        let Some(rev) = &node.step.review_config else {
            continue;
        };
        if rev.bounce_targets.is_empty() {
            continue;
        }
        let target_nodes: Vec<usize> = rev
            .bounce_targets
            .iter()
            .filter_map(|id| node_by_id.get(id.as_str()).copied())
            .collect();
        if target_nodes.is_empty() {
            continue;
        }

        let target_cols: HashSet<usize> = target_nodes.iter().map(|&i| nodes[i].col).collect();
        let (target_x, target_y) = if target_cols.len() == 1 {
            let only_col = nodes[target_nodes[0]].col;
            if let Some(&group_idx) = group_by_col.get(&only_col).filter(|_| target_nodes.len() > 1) {
                let grp = &groups[group_idx];
                (round_js(grp.x + grp.width / 2.0), grp.y + grp.height + 2.0)
            } else {
                let Some(&last_idx) = target_nodes.last() else { continue };
                let last_target = &nodes[last_idx];
                (round_js(last_target.x + last_target.width / 2.0), last_target.y + last_target.height + 2.0)
            }
        } else {
            let Some(leftmost) = target_nodes
                .iter()
                .map(|&i| &nodes[i])
                .reduce(|a, b| if a.x <= b.x { a } else { b })
            else {
                continue;
            };
            (round_js(leftmost.x + leftmost.width / 2.0), leftmost.y + leftmost.height + 2.0)
        };

        let start_x = round_js(node.x + node.width / 2.0);
        let start_y = node.y + node.height + 2.0;
        let lane_y = round_js(
            content_bottom + 24.0 + bounce_arcs.len() as f64 * arc_step_y,
        );
        let corner_r = 10.0;
        let dir = if target_x <= start_x { -1.0 } else { 1.0 };
        let path = format!(
            "M {} {} L {} {} Q {} {} {} {} L {} {} Q {} {} {} {} L {} {}",
            fmt_num(start_x),
            fmt_num(start_y),
            fmt_num(start_x),
            fmt_num(lane_y - corner_r),
            fmt_num(start_x),
            fmt_num(lane_y),
            fmt_num(start_x + dir * corner_r),
            fmt_num(lane_y),
            fmt_num(target_x - dir * corner_r),
            fmt_num(lane_y),
            fmt_num(target_x),
            fmt_num(lane_y),
            fmt_num(target_x),
            fmt_num(lane_y - corner_r),
            fmt_num(target_x),
            fmt_num(target_y + 4.0)
        );

        let label = match rev.mode {
            WorkflowBounceMode::Auto => {
                format!("Reject → Bounce (auto ≤{})", rev.max_bounces)
            }
            WorkflowBounceMode::Manual => "Reject → Bounce target step".to_string(),
        };

        bounce_arcs.push(FlowchartBounceArc {
            id: format!("bounce:{}", node.step.id),
            from_id: node.step.id.clone(),
            target_ids: target_nodes
                .iter()
                .map(|&i| nodes[i].step.id.clone())
                .collect(),
            mode: rev.mode,
            max_bounces: rev.max_bounces,
            path,
            label,
            label_x: round_js((start_x + target_x) / 2.0),
            label_y: lane_y,
        });
        max_arc_bottom = max_arc_bottom.max(lane_y + 18.0);
    }

    FlowchartLayout {
        width: round_js(content_right + pad_x),
        height: round_js(
            max_arc_bottom
                + if bounce_arcs.is_empty() {
                    pad_top
                } else {
                    12.0
                },
        ),
        nodes,
        groups,
        edges,
        bounce_arcs,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_plugin_workflows::types::{WorkflowReviewConfig, WorkflowWorkspaceMode};

    fn step(id: &str, deps: &[&str], kind: WorkflowStepKind) -> WorkflowStepSpec {
        WorkflowStepSpec {
            id: id.to_string(),
            title: id.to_string(),
            kind,
            deps: deps.iter().map(|dep| dep.to_string()).collect(),
            role_prompt: String::new(),
            agent: "pi".to_string(),
            provider: None,
            model: None,
            effort: None,
            permission: "default".to_string(),
            workspace_mode: WorkflowWorkspaceMode::Shared,
            input_artifacts: Vec::new(),
            output_artifacts: Vec::new(),
            review_config: None,
            extra: serde_json::Map::new(),
        }
    }

    fn reviewer_steps() -> Vec<WorkflowStepSpec> {
        let mut reviewer = step(
            "reviewer",
            &["backend", "frontend", "tests"],
            WorkflowStepKind::Agent,
        );
        reviewer.review_config = Some(WorkflowReviewConfig {
            bounce_targets: vec![
                "backend".into(),
                "frontend".into(),
                "tests".into(),
            ],
            mode: WorkflowBounceMode::Auto,
            max_bounces: 2,
        });
        vec![
            step("planner", &[], WorkflowStepKind::Agent),
            step("contract_gate", &["planner"], WorkflowStepKind::Gate),
            step("backend", &["contract_gate"], WorkflowStepKind::Agent),
            step("frontend", &["contract_gate"], WorkflowStepKind::Agent),
            step("tests", &["contract_gate"], WorkflowStepKind::Agent),
            reviewer,
            step("signoff", &["reviewer"], WorkflowStepKind::Signoff),
        ]
    }

    #[test]
    fn flowchart_has_parallel_group_edges_and_bounce_arc() {
        let steps = reviewer_steps();
        let layout = compute_flowchart_layout(&steps, false);

        assert_eq!(layout.nodes.len(), 7);
        assert_eq!(layout.groups.len(), 1);
        assert_eq!(
            layout.groups[0].step_ids,
            vec!["backend", "frontend", "tests"]
        );
        assert_eq!(layout.groups[0].label, "Parallel · 3 agents");
        assert_eq!(layout.edges.len(), 8); // 1 + 3 + 3 + 1
        assert_eq!(layout.bounce_arcs.len(), 1);
        let arc = &layout.bounce_arcs[0];
        assert_eq!(arc.from_id, "reviewer");
        assert_eq!(arc.target_ids, vec!["backend", "frontend", "tests"]);
        assert_eq!(arc.id, "bounce:reviewer");
        assert_eq!(arc.mode, WorkflowBounceMode::Auto);
        assert_eq!(arc.max_bounces, 2);
        assert_eq!(arc.label, "Reject → Bounce (auto ≤2)");
        assert!(layout.width > 800.0, "width was {}", layout.width);
        assert!(layout.height > 300.0, "height was {}", layout.height);

        // Every node inside the parallel stage sits inside its group box.
        let grp = &layout.groups[0];
        for id in &grp.step_ids {
            let node = layout.nodes.iter().find(|n| &n.step.id == id).unwrap();
            assert!(node.x >= grp.x && node.x + node.width <= grp.x + grp.width);
            assert!(node.y >= grp.y && node.y + node.height <= grp.y + grp.height);
        }

        // Single-node columns are vertically centered around the parallel stage.
        let planner = layout.nodes.iter().find(|n| n.step.id == "planner").unwrap();
        let signoff = layout.nodes.iter().find(|n| n.step.id == "signoff").unwrap();
        let grp_center = grp.y + grp.height / 2.0;
        assert!(((planner.y + planner.height / 2.0) - grp_center).abs() <= 2.0);
        assert!(((signoff.y + signoff.height / 2.0) - grp_center).abs() <= 2.0);

        // Compact mode produces smaller dimensions.
        let compact = compute_flowchart_layout(&steps, true);
        assert!(compact.width < layout.width);
        assert!(compact.height < layout.height);
        assert_eq!(compact.nodes.len(), 7);

        // Empty graph returns zero dimensions.
        let empty = compute_flowchart_layout(&[], false);
        assert_eq!(empty.width, 0.0);
        assert_eq!(empty.height, 0.0);
        assert!(empty.nodes.is_empty());
        assert!(empty.groups.is_empty());
        assert!(empty.edges.is_empty());
        assert!(empty.bounce_arcs.is_empty());
    }

    #[test]
    fn edges_reference_existing_nodes_and_paths_parse() {
        let layout = compute_flowchart_layout(&reviewer_steps(), false);
        let ids: HashSet<&str> = layout.nodes.iter().map(|n| n.step.id.as_str()).collect();
        assert_eq!(layout.edges[0].id, "planner->contract_gate");
        for edge in &layout.edges {
            assert!(ids.contains(edge.from_id.as_str()));
            assert!(ids.contains(edge.to_id.as_str()));
            assert_eq!(edge.id, format!("{}->{}", edge.from_id, edge.to_id));
            let cmds = parse_path(&edge.path);
            assert_eq!(cmds.len(), 2, "edge path {:?}", edge.path);
            assert!(matches!(cmds[0], PathCmd::MoveTo(x, y) if x == edge.x1 && y == edge.y1));
            assert!(matches!(cmds[1], PathCmd::CubicTo(..)));
        }

        let arc = &layout.bounce_arcs[0];
        let cmds = parse_path(&arc.path);
        assert_eq!(cmds.len(), 6, "bounce path {:?}", arc.path);
        assert!(matches!(cmds[0], PathCmd::MoveTo(..)));
        assert!(matches!(cmds[1], PathCmd::LineTo(..)));
        assert!(matches!(cmds[2], PathCmd::QuadTo(..)));
        assert!(matches!(cmds[3], PathCmd::LineTo(..)));
        assert!(matches!(cmds[4], PathCmd::QuadTo(..)));
        assert!(matches!(cmds[5], PathCmd::LineTo(..)));
    }

    #[test]
    fn long_horizontal_jump_lifts_control_points() {
        // a(col0) -> b(col1) -> d(col2) where d also depends on a, so the
        // a->d edge spans col 0 to col 2 with the same vertical center.
        let steps = vec![
            step("a", &[], WorkflowStepKind::Agent),
            step("b", &["a"], WorkflowStepKind::Agent),
            step("d", &["b", "a"], WorkflowStepKind::Agent),
        ];
        let layout = compute_flowchart_layout(&steps, false);
        let a = layout.nodes.iter().find(|n| n.step.id == "a").unwrap();
        let d = layout.nodes.iter().find(|n| n.step.id == "d").unwrap();
        assert_eq!(a.col, 0);
        assert_eq!(d.col, 2);
        let edge = layout
            .edges
            .iter()
            .find(|e| e.from_id == "a" && e.to_id == "d")
            .unwrap();
        assert_eq!(edge.y1, edge.y2);
        let PathCmd::CubicTo(_, c1y, _, c2y, _, _) = parse_path(&edge.path)[1] else {
            panic!("expected cubic");
        };
        assert!(c1y < edge.y1, "expected lifted control point, got {c1y}");
        assert_eq!(c1y, c2y);
    }

    #[test]
    fn bounce_targets_pick_group_center_single_target_and_leftmost() {
        // Single target in its own single-node column: target is that node's bottom center.
        let mut reviewer = step("reviewer", &["dev"], WorkflowStepKind::Agent);
        reviewer.review_config = Some(WorkflowReviewConfig {
            bounce_targets: vec!["dev".into()],
            mode: WorkflowBounceMode::Manual,
            max_bounces: 1,
        });
        let steps = vec![step("dev", &[], WorkflowStepKind::Agent), reviewer];
        let layout = compute_flowchart_layout(&steps, false);
        let arc = &layout.bounce_arcs[0];
        assert_eq!(arc.label, "Reject → Bounce target step");
        assert_eq!(arc.target_ids, vec!["dev"]);
        let dev = layout.nodes.iter().find(|n| n.step.id == "dev").unwrap();
        assert_eq!(arc.target_ids.len(), 1);
        let reviewer_node = layout
            .nodes
            .iter()
            .find(|n| n.step.id == "reviewer")
            .unwrap();
        let start_x = (reviewer_node.x + reviewer_node.width / 2.0).round();
        let dev_x = (dev.x + dev.width / 2.0).round();
        assert_eq!(arc.label_x, ((start_x + dev_x) / 2.0).round());

        // Missing targets are filtered out; a proposal with only missing targets emits nothing.
        let mut solo = step("solo", &[], WorkflowStepKind::Agent);
        solo.review_config = Some(WorkflowReviewConfig {
            bounce_targets: vec!["ghost".into()],
            mode: WorkflowBounceMode::Auto,
            max_bounces: 3,
        });
        let layout = compute_flowchart_layout(&[solo], false);
        assert!(layout.bounce_arcs.is_empty());

        // Two parallel targets in one stage: arc points at the group's bottom center.
        let mut multi_reviewer = step("rev", &["x", "y"], WorkflowStepKind::Agent);
        multi_reviewer.review_config = Some(WorkflowReviewConfig {
            bounce_targets: vec!["x".into(), "y".into()],
            mode: WorkflowBounceMode::Auto,
            max_bounces: 2,
        });
        let layout = compute_flowchart_layout(
            &[
                step("x", &[], WorkflowStepKind::Agent),
                step("y", &[], WorkflowStepKind::Agent),
                multi_reviewer,
            ],
            false,
        );
        assert_eq!(layout.groups.len(), 1);
        let group = &layout.groups[0];
        let arc = &layout.bounce_arcs[0];
        // target_x = group center, so label_x = (start_x + target_x) / 2.
        let rev = layout.nodes.iter().find(|n| n.step.id == "rev").unwrap();
        let start_x = (rev.x + rev.width / 2.0).round();
        let expected_target_x = (group.x + group.width / 2.0).round();
        assert_eq!(arc.label_x, ((start_x + expected_target_x) / 2.0).round());
    }

    #[test]
    fn layout_matches_ts_reference_snapshot() {
        // Numbers produced by the original `computeFlowchartLayout` in
        // `src/plugins/workflows/model.ts` for the same 7-step fixture.
        let layout = compute_flowchart_layout(&reviewer_steps(), false);
        assert_eq!(layout.width, 1282.0);
        assert_eq!(layout.height, 416.0);
        let nodes: Vec<(&str, f64, f64, f64, f64)> = layout
            .nodes
            .iter()
            .map(|n| (n.step.id.as_str(), n.x, n.y, n.width, n.height))
            .collect();
        assert_eq!(
            nodes,
            vec![
                ("planner", 20.0, 144.0, 214.0, 92.0),
                ("contract_gate", 290.0, 153.0, 168.0, 74.0),
                ("backend", 526.0, 46.0, 214.0, 92.0),
                ("frontend", 526.0, 152.0, 214.0, 92.0),
                ("tests", 526.0, 258.0, 214.0, 92.0),
                ("reviewer", 808.0, 144.0, 214.0, 92.0),
                ("signoff", 1078.0, 147.0, 184.0, 86.0),
            ]
        );
        let group = &layout.groups[0];
        assert_eq!(
            (group.col, group.x, group.y, group.width, group.height),
            (2, 514.0, 18.0, 238.0, 344.0)
        );
        let edge = layout
            .edges
            .iter()
            .find(|e| e.id == "contract_gate->backend")
            .unwrap();
        assert_eq!(
            (
                edge.x1, edge.y1, edge.x2, edge.y2, edge.path.as_str()
            ),
            (
                458.0,
                190.0,
                526.0,
                92.0,
                "M 458 190 C 491 190, 493 92, 526 92"
            )
        );
        let arc = &layout.bounce_arcs[0];
        assert_eq!(
            arc.path,
            "M 915 238 L 915 376 Q 915 386 905 386 L 643 386 Q 633 386 633 376 L 633 368"
        );
        assert_eq!((arc.label_x, arc.label_y), (774.0, 386.0));
    }

    #[test]
    fn clamp_zoom_matches_python_and_ts_bounds() {
        assert_eq!(clamp_zoom(0.1), MIN_ZOOM);
        assert_eq!(clamp_zoom(9.0), MAX_ZOOM);
        assert_eq!(clamp_zoom(1.0), 1.0);
        assert_eq!(clamp_zoom(1.23456), 1.235);
        assert_eq!(clamp_zoom(0.4999), 0.5);
        assert_eq!(clamp_zoom(2.2004), 2.2);
        assert_eq!(DRAG_THRESHOLD_PX, 5.0);
    }

    #[test]
    fn parse_path_handles_commas_and_rejects_junk() {
        let cmds = parse_path("M 10 20 C 30 20, 70 80, 90 80");
        assert_eq!(
            cmds,
            vec![
                PathCmd::MoveTo(10.0, 20.0),
                PathCmd::CubicTo(30.0, 20.0, 70.0, 80.0, 90.0, 80.0)
            ]
        );
        assert!(parse_path("").is_empty());
        assert!(parse_path("garbage").is_empty());
        assert_eq!(
            parse_path("M 1 2 L 3 4"),
            vec![PathCmd::MoveTo(1.0, 2.0), PathCmd::LineTo(3.0, 4.0)]
        );
    }
}
