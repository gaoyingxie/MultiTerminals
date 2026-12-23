//! Custom GPUI `Element` that paints the Workflows DAG canvas: stage groups,
//! Bezier edges, bounce arcs, and node cards. No Tauri, daemon or filesystem
//! access.

use std::collections::HashMap;

use gpui::{
    fill, font, outline, point, px, relative, size, App, BorderStyle, Bounds, ContentMask, Element,
    ElementId, Entity, FontWeight, GlobalElementId, InspectorElementId, LayoutId, Pixels, Point,
    SharedString, Style, TextAlign, TextRun, Window,
};
use mt_gpui_theme::{Color, GraphiteTheme, MONO_FONT_FAMILY, UI_FONT_FAMILY};
use mt_plugin_workflows::types::{
    WorkflowStepKind, WorkflowStepRun, WorkflowStepStatus, WorkflowWorkspaceMode,
};

use crate::flowchart::{parse_path, FlowchartLayout, PathCmd};
use crate::model::{format_step_model_line, format_tokens_compact, step_status_label};
use crate::viewport::{edge_state, EdgeState};
use crate::view::WorkflowCanvas;

/// Everything the paint pass needs, captured during prepaint so the paint
/// closure never borrows the entity while `window` is being mutated.
pub struct PaintSnapshot {
    pub layout: FlowchartLayout,
    pub step_runs: Option<HashMap<String, WorkflowStepRun>>,
    pub selected_step_id: Option<String>,
    pub hovered_step_id: Option<String>,
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
    pub theme: GraphiteTheme,
    pub compact: bool,
}

pub struct WorkflowCanvasElement {
    view: Entity<WorkflowCanvas>,
}

impl WorkflowCanvasElement {
    pub fn new(view: Entity<WorkflowCanvas>) -> Self {
        Self { view }
    }
}

impl Element for WorkflowCanvasElement {
    type RequestLayoutState = ();
    type PrepaintState = PaintSnapshot;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let view = self.view.clone();
        view.update(cx, |view, _cx| {
            view.prepare_frame(bounds);
            view.paint_snapshot()
        })
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        paint_snapshot(bounds, prepaint, window, cx);
    }
}

struct CanvasTransform {
    left: Pixels,
    top: Pixels,
    pan_x: f32,
    pan_y: f32,
    zoom: f32,
}

impl CanvasTransform {
    fn x(&self, world: f64) -> Pixels {
        self.left + px(self.pan_x + world as f32 * self.zoom)
    }

    fn y(&self, world: f64) -> Pixels {
        self.top + px(self.pan_y + world as f32 * self.zoom)
    }

    fn point(&self, world_x: f64, world_y: f64) -> Point<Pixels> {
        point(self.x(world_x), self.y(world_y))
    }

    fn rect(&self, x: f64, y: f64, width: f64, height: f64) -> Bounds<Pixels> {
        Bounds::new(
            self.point(x, y),
            size(
                px(width as f32 * self.zoom),
                px(height as f32 * self.zoom),
            ),
        )
    }
}

fn fade(color: Color, opacity: f32) -> Color {
    color.with_alpha(color.a * opacity)
}

fn edge_color(theme: &GraphiteTheme, state: EdgeState) -> Color {
    match state {
        EdgeState::Idle => theme.rule_strong,
        EdgeState::Done => theme.ok,
        EdgeState::Active => theme.accent,
        EdgeState::Gate => theme.warn,
        EdgeState::Failed => theme.danger,
    }
}

fn status_color(theme: &GraphiteTheme, status: WorkflowStepStatus) -> Color {
    match status {
        WorkflowStepStatus::Running => theme.accent,
        WorkflowStepStatus::Completed => theme.ok,
        WorkflowStepStatus::WaitingGate
        | WorkflowStepStatus::WaitingSignoff
        | WorkflowStepStatus::Interrupted => theme.warn,
        WorkflowStepStatus::Failed => theme.danger,
        WorkflowStepStatus::Pending
        | WorkflowStepStatus::Ready
        | WorkflowStepStatus::Skipped
        | WorkflowStepStatus::Cancelled => theme.fg_faint,
    }
}

fn make_runs(
    text: &str,
    color: Color,
    mono: bool,
    weight: FontWeight,
) -> Vec<TextRun> {
    let family = SharedString::from(if mono { MONO_FONT_FAMILY } else { UI_FONT_FAMILY });
    let mut text_font = font(family);
    text_font.weight = weight;
    vec![TextRun {
        len: text.len(),
        font: text_font,
        color: color.to_hsla(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }]
}

fn measure_text(
    window: &Window,
    text: &str,
    size: f32,
    color: Color,
    mono: bool,
    weight: FontWeight,
) -> Pixels {
    if text.is_empty() || size <= 0.0 {
        return px(0.0);
    }
    let runs = make_runs(text, color, mono, weight);
    window
        .text_system()
        .shape_line(SharedString::from(text.to_string()), px(size), &runs, None)
        .width()
}

#[derive(Clone, Copy)]
struct TextStyle {
    size: f32,
    color: Color,
    mono: bool,
    weight: FontWeight,
}

/// Shape and paint a single line, returning its measured width.
fn paint_text(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin: Point<Pixels>,
    style: TextStyle,
) -> Pixels {
    if text.is_empty() || style.size <= 0.0 {
        return px(0.0);
    }
    let runs = make_runs(text, style.color, style.mono, style.weight);
    let line = window.text_system().shape_line(
        SharedString::from(text.to_string()),
        px(style.size),
        &runs,
        None,
    );
    let width = line.width();
    let line_height = px(style.size * 1.35);
    let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
    width
}

fn paint_circle(window: &mut Window, center: Point<Pixels>, radius: Pixels, color: Color) {
    let bounds = Bounds::new(
        point(center.x - radius, center.y - radius),
        size(radius * 2.0, radius * 2.0),
    );
    window.paint_quad(fill(bounds, color.to_hsla()).corner_radii(radius));
}

fn paint_path_commands(
    window: &mut Window,
    path: &str,
    transform: &CanvasTransform,
    width: f32,
    dash: Option<[f32; 2]>,
    trim_end_world: f64,
    color: Color,
) {
    let mut commands = parse_path(path);
    if commands.is_empty() {
        return;
    }
    // Pull the final endpoint slightly back along its incoming tangent so
    // stroke caps don't poke past the offset arrowhead into a node's border.
    if trim_end_world > 0.0 {
        let mut current = (0.0_f64, 0.0_f64);
        let last_idx = commands.len() - 1;
        for cmd in &commands[..last_idx] {
            match *cmd {
                PathCmd::MoveTo(x, y)
                | PathCmd::LineTo(x, y)
                | PathCmd::QuadTo(_, _, x, y)
                | PathCmd::CubicTo(_, _, _, _, x, y) => current = (x, y),
            }
        }
        match &mut commands[last_idx] {
            PathCmd::LineTo(x, y) => {
                let dx = *x - current.0;
                let dy = *y - current.1;
                let len = (dx * dx + dy * dy).sqrt();
                if len > trim_end_world + 1.0 {
                    *x -= dx / len * trim_end_world;
                    *y -= dy / len * trim_end_world;
                }
            }
            PathCmd::QuadTo(cx, cy, x, y) => {
                let dx = *x - *cx;
                let dy = *y - *cy;
                let len = (dx * dx + dy * dy).sqrt();
                if len > trim_end_world + 1.0 {
                    *x -= dx / len * trim_end_world;
                    *y -= dy / len * trim_end_world;
                }
            }
            PathCmd::CubicTo(_, _, c2x, c2y, x, y) => {
                let dx = *x - *c2x;
                let dy = *y - *c2y;
                let len = (dx * dx + dy * dy).sqrt();
                if len > trim_end_world + 1.0 {
                    *x -= dx / len * trim_end_world;
                    *y -= dy / len * trim_end_world;
                }
            }
            PathCmd::MoveTo(_, _) => {}
        }
    }
    let mut builder = gpui::PathBuilder::stroke(px(width.max(0.5)));
    if let Some([a, b]) = dash {
        builder = builder.dash_array(&[px(a), px(b)]);
    }
    let mut started = false;
    for command in commands {
        match command {
            PathCmd::MoveTo(x, y) => {
                builder.move_to(transform.point(x, y));
                started = true;
            }
            PathCmd::LineTo(x, y) => {
                if started {
                    builder.line_to(transform.point(x, y));
                }
            }
            PathCmd::QuadTo(cx, cy, x, y) => {
                if started {
                    builder.curve_to(transform.point(x, y), transform.point(cx, cy));
                }
            }
            PathCmd::CubicTo(c1x, c1y, c2x, c2y, x, y) => {
                if started {
                    builder.cubic_bezier_to(
                        transform.point(x, y),
                        transform.point(c1x, c1y),
                        transform.point(c2x, c2y),
                    );
                }
            }
        }
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color.to_hsla());
    }
}

/// Paint an arrowhead at the end of a path, oriented along its last segment.
/// `size_world` is in layout units so the head scales with zoom; `tip_clearance`
/// pulls the tip back from the target node border so it never crowds node text.
fn paint_arrow(
    window: &mut Window,
    path: &str,
    transform: &CanvasTransform,
    size_world: f64,
    tip_clearance: f64,
    color: Color,
) {
    let commands = parse_path(path);
    let mut current = (0.0_f64, 0.0_f64);
    let mut last: Option<((f64, f64), (f64, f64))> = None;
    for command in commands {
        match command {
            PathCmd::MoveTo(x, y) => current = (x, y),
            PathCmd::LineTo(x, y) => {
                last = Some((current, (x, y)));
                current = (x, y);
            }
            PathCmd::QuadTo(cx, cy, x, y) => {
                last = Some(((cx, cy), (x, y)));
                current = (x, y);
            }
            PathCmd::CubicTo(_c1x, _c1y, c2x, c2y, x, y) => {
                last = Some(((c2x, c2y), (x, y)));
                current = (x, y);
            }
        }
    }
    let Some((prev, end)) = last else {
        return;
    };
    let dx = end.0 - prev.0;
    let dy = end.1 - prev.1;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-6 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    // Perpendicular unit vector.
    let nx = -uy;
    let ny = ux;
    let tip_x = end.0 - ux * tip_clearance;
    let tip_y = end.1 - uy * tip_clearance;
    let half = size_world * 0.44;
    let base_x = tip_x - ux * size_world;
    let base_y = tip_y - uy * size_world;
    let points = [
        transform.point(tip_x, tip_y),
        transform.point(base_x + nx * half, base_y + ny * half),
        transform.point(base_x - nx * half, base_y - ny * half),
    ];
    let mut builder = gpui::PathBuilder::fill();
    builder.add_polygon(&points, true);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color.to_hsla());
    }
}

fn paint_snapshot(
    bounds: Bounds<Pixels>,
    snapshot: &PaintSnapshot,
    window: &mut Window,
    cx: &mut App,
) {
    let theme = snapshot.theme;
    let zoom = snapshot.zoom;
    let transform = CanvasTransform {
        left: bounds.left(),
        top: bounds.top(),
        pan_x: snapshot.pan_x,
        pan_y: snapshot.pan_y,
        zoom,
    };

    window.paint_quad(fill(bounds, theme.canvas.to_hsla()));

    draw_groups(&transform, snapshot, window, cx);
    draw_edges(&transform, snapshot, window, cx);
    draw_bounce_arcs(&transform, snapshot, window, cx);
    draw_nodes(&transform, snapshot, window, cx);
}

fn draw_groups(
    transform: &CanvasTransform,
    snapshot: &PaintSnapshot,
    window: &mut Window,
    cx: &mut App,
) {
    let theme = snapshot.theme;
    let zoom = snapshot.zoom;
    for group in &snapshot.layout.groups {
        let any_running = snapshot.step_runs.as_ref().is_some_and(|runs| {
            group
                .step_ids
                .iter()
                .any(|id| runs.get(id).is_some_and(|r| r.status == WorkflowStepStatus::Running))
        });
        let all_done = snapshot.step_runs.as_ref().is_some_and(|runs| {
            !group.step_ids.is_empty()
                && group.step_ids.iter().all(|id| {
                    runs.get(id)
                        .is_some_and(|r| r.status == WorkflowStepStatus::Completed)
                })
        });
        let fill_color = if any_running {
            theme.accent_wash
        } else {
            theme.surface.with_alpha(0.42)
        };
        let border = if any_running {
            theme.accent
        } else if all_done {
            theme.ok.with_alpha(0.6)
        } else {
            theme.rule_strong
        };
        let rect = transform.rect(group.x, group.y, group.width, group.height);
        let mut quad = fill(rect, fill_color.to_hsla())
            .corner_radii(px(5.0 * zoom))
            .border_widths(px((1.25 * zoom).max(1.0)))
            .border_color(border.to_hsla());
        quad.border_style = BorderStyle::Dashed;
        window.paint_quad(quad);
        paint_text(
            window,
            cx,
            &group.label.to_uppercase(),
            point(transform.x(group.x + 10.0), transform.y(group.y + 7.0)),
            TextStyle {
                size: (9.5 * zoom).max(7.0),
                color: theme.fg_faint,
                mono: true,
                weight: FontWeight::SEMIBOLD,
            },
        );
    }
}

fn draw_edges(
    transform: &CanvasTransform,
    snapshot: &PaintSnapshot,
    window: &mut Window,
    _cx: &mut App,
) {
    let theme = snapshot.theme;
    let zoom = snapshot.zoom;
    for edge in &snapshot.layout.edges {
        let state = match &snapshot.step_runs {
            Some(runs) => edge_state(
                runs.get(&edge.from_id).map(|r| r.status),
                runs.get(&edge.to_id).map(|r| r.status),
            ),
            None => EdgeState::Idle,
        };
        let color = edge_color(&theme, state);
        let base_width = match state {
            EdgeState::Active | EdgeState::Gate => 2.0,
            _ => 1.75,
        };
        let dash = if state == EdgeState::Active {
            Some([6.0 * zoom, 4.0 * zoom])
        } else {
            None
        };
        paint_path_commands(
            window,
            &edge.path,
            transform,
            base_width * zoom,
            dash,
            5.0,
            color,
        );
        paint_arrow(window, &edge.path, transform, 8.5, 3.0, color);

        let port_color = match state {
            EdgeState::Idle => theme.rule_strong,
            _ => color,
        };
        let radius = px((2.25 * zoom).max(1.5));
        paint_circle(window, transform.point(edge.x1, edge.y1), radius, port_color);
    }
}

fn draw_bounce_arcs(
    transform: &CanvasTransform,
    snapshot: &PaintSnapshot,
    window: &mut Window,
    cx: &mut App,
) {
    let theme = snapshot.theme;
    let zoom = snapshot.zoom;
    for arc in &snapshot.layout.bounce_arcs {
        let from_run = snapshot
            .step_runs
            .as_ref()
            .and_then(|runs| runs.get(&arc.from_id));
        let triggered = from_run.is_some_and(|run| run.bounce_count > 0);
        let color = if triggered {
            theme.danger
        } else {
            fade(theme.danger, 0.7)
        };
        paint_path_commands(
            window,
            &arc.path,
            transform,
            (if triggered { 2.0 } else { 1.5 }) * zoom,
            Some([5.0 * zoom, 4.0 * zoom]),
            4.0,
            color,
        );
        paint_arrow(window, &arc.path, transform, 8.5, 2.5, color);

        let label = if triggered {
            format!(
                "{} · {}×",
                arc.label,
                from_run.map(|run| run.bounce_count).unwrap_or(0)
            )
        } else {
            arc.label.clone()
        };
        let chars = label.chars().count() as f32;
        let pill_w = px((140.0_f32.max(chars * 6.8 + 26.0)).min(280.0) * zoom);
        let pill_h = px(22.0 * zoom);
        let center = transform.point(arc.label_x, arc.label_y);
        let pill_bounds = Bounds::new(
            point(center.x - pill_w / 2.0, center.y - pill_h / 2.0),
            size(pill_w, pill_h),
        );
        let fill_color = if triggered {
            theme.danger_wash
        } else {
            theme.surface
        };
        let border = if triggered {
            theme.danger
        } else {
            theme.danger.with_alpha(0.48)
        };
        window.paint_quad(
            outline(pill_bounds, border.to_hsla(), BorderStyle::Solid)
                .corner_radii(px(4.0 * zoom))
                .background(fill_color.to_hsla()),
        );
        let label_size = (10.0 * zoom).max(7.0);
        let label_color = if triggered {
            theme.danger
        } else {
            fade(theme.danger, 0.8)
        };
        let runs = make_runs(&label, label_color, true, FontWeight::MEDIUM);
        let line = window.text_system().shape_line(
            SharedString::from(label),
            px(label_size),
            &runs,
            None,
        );
        let line_height = px(label_size * 1.35);
        let _ = line.paint(
            point(pill_bounds.left(), center.y - line_height / 2.0),
            line_height,
            TextAlign::Center,
            Some(pill_w),
            window,
            cx,
        );
    }
}

fn paint_node(
    transform: &CanvasTransform,
    snapshot: &PaintSnapshot,
    window: &mut Window,
    cx: &mut App,
    idx: usize,
    node: &crate::flowchart::FlowchartNodeLayout,
) {
    let theme = snapshot.theme;
    let zoom = snapshot.zoom;
    let compact = snapshot.compact;
    let step = &node.step;
    let sr = snapshot
        .step_runs
        .as_ref()
        .and_then(|runs| runs.get(&step.id));
    let has_runs = snapshot.step_runs.is_some();
    let status = sr.map_or(WorkflowStepStatus::Pending, |run| run.status);
    let is_selected = snapshot.selected_step_id.as_deref() == Some(step.id.as_str());
    let is_hovered = snapshot.hovered_step_id.as_deref() == Some(step.id.as_str());
    let opacity = if status == WorkflowStepStatus::Skipped {
        0.56
    } else {
        1.0
    };

    let node_bounds = transform.rect(node.x, node.y, node.width, node.height);
    let radius = px(5.0 * zoom).max(px(2.0));

    // Base surface + kind/selection/hover washes.
    window.paint_quad(fill(node_bounds, theme.surface.to_hsla()).corner_radii(radius));
    match step.kind {
        WorkflowStepKind::Gate => {
            window.paint_quad(
                fill(node_bounds, fade(theme.warn, 0.08).to_hsla()).corner_radii(radius),
            );
        }
        WorkflowStepKind::Signoff => {
            window.paint_quad(
                fill(node_bounds, fade(theme.fg, 0.07).to_hsla()).corner_radii(radius),
            );
        }
        WorkflowStepKind::Agent => {}
    }
    if is_selected {
        window.paint_quad(
            fill(node_bounds, theme.accent_wash.to_hsla()).corner_radii(radius),
        );
    } else if is_hovered {
        window.paint_quad(
            fill(node_bounds, theme.row_active.to_hsla()).corner_radii(radius),
        );
    }

    let mut border_color = theme.rule;
    let mut top_color = theme.rule_strong;
    match step.kind {
        WorkflowStepKind::Gate => {
            border_color = fade(theme.warn, 0.45);
            top_color = theme.warn;
        }
        WorkflowStepKind::Signoff => {
            border_color = fade(theme.accent, 0.42);
            top_color = theme.accent;
        }
        WorkflowStepKind::Agent => {}
    }
    match status {
        WorkflowStepStatus::Running => {
            border_color = theme.accent_ring;
            top_color = theme.accent;
        }
        WorkflowStepStatus::WaitingGate | WorkflowStepStatus::WaitingSignoff => {
            border_color = theme.warn;
            top_color = theme.warn;
        }
        WorkflowStepStatus::Completed => {
            border_color = fade(theme.ok, 0.42);
            top_color = theme.ok;
        }
        WorkflowStepStatus::Failed => {
            border_color = theme.danger_ring;
            top_color = theme.danger;
        }
        _ => {}
    }
    if is_selected {
        border_color = theme.accent_ring_strong;
    }
    let border_width = (zoom).max(1.0);
    window.paint_quad(
        outline(node_bounds, fade(border_color, opacity).to_hsla(), BorderStyle::Solid)
            .corner_radii(radius)
            .border_widths(px(border_width)),
    );
    let top_w = (2.0 * zoom).max(2.0);
    let top_inset = px(6.0 * zoom).min(node_bounds.size.width / 2.0);
    let top_line = Bounds::new(
        point(node_bounds.left() + top_inset, node_bounds.top()),
        size(
            (node_bounds.size.width - top_inset * 2.0).max(px(0.0)),
            px(top_w),
        ),
    );
    window.paint_quad(fill(top_line, fade(top_color, opacity).to_hsla()));

    if is_selected {
        let ring = 2.0 * zoom;
        let ring_bounds = Bounds::new(
            point(node_bounds.left() - px(ring), node_bounds.top() - px(ring)),
            size(
                node_bounds.size.width + px(ring * 2.0),
                node_bounds.size.height + px(ring * 2.0),
            ),
        );
        window.paint_quad(
            outline(ring_bounds, theme.accent_ring_strong.to_hsla(), BorderStyle::Solid)
                .corner_radii(radius + px(ring))
                .border_widths(px((2.0 * zoom).max(1.5))),
        );
    }

    // Compute clamped font sizes first so line-height math matches actual
    // painted glyph metrics and status labels always keep >= 6px bottom margin.
    let title_size = ((if compact { 10.5 } else { 12.0 }) * zoom).max(8.0);
    let meta_size = ((if compact { 9.5 } else { 10.5 }) * zoom).max(7.5);
    let footer_size = ((if compact { 9.0 } else { 10.0 }) * zoom).max(7.5);
    let title_line_h = title_size * 1.25;
    let pad_left = ((if compact { 9.0 } else { 11.0 }) * zoom).max(7.0);
    let pad_top = ((if compact { 6.5 } else { 8.5 }) * zoom).max(5.5);
    let pad_bottom = ((if compact { 7.5 } else { 9.5 }) * zoom).max(6.5);
    let top_y = node_bounds.top() + px(pad_top);

    window.with_content_mask(Some(ContentMask { bounds: node_bounds }), |window| {
        let mut x = node_bounds.left() + px(pad_left);
        if has_runs {
            let dot_r = px((3.5 * zoom).max(2.0));
            let dot_center = point(x + dot_r, top_y + px(title_line_h * 0.5));
            paint_circle(
                window,
                dot_center,
                dot_r,
                fade(status_color(&theme, status), opacity),
            );
            x += px((7.0 + 6.0) * zoom);
        } else {
            let number = format!("{:02}", idx + 1);
            let width = paint_text(
                window,
                cx,
                &number,
                point(x, top_y),
                TextStyle {
                    size: (10.0 * zoom).max(7.0),
                    color: fade(theme.fg_faint, opacity),
                    mono: true,
                    weight: FontWeight::SEMIBOLD,
                },
            );
            x = x + width + px(6.0 * zoom);
        }

        let title_width = paint_text(
            window,
            cx,
            &step.title,
            point(x, top_y),
            TextStyle {
                size: title_size.max(7.0),
                color: fade(theme.fg, opacity),
                mono: false,
                weight: FontWeight::SEMIBOLD,
            },
        );
        if let Some(run) = sr {
            if run.attempt > 1 {
                paint_text(
                    window,
                    cx,
                    &format!("×{}", run.attempt),
                    point(x + title_width + px(4.0 * zoom), top_y),
                    TextStyle {
                        size: (10.0 * zoom).max(7.0),
                        color: fade(theme.warn, opacity),
                        mono: true,
                        weight: FontWeight::MEDIUM,
                    },
                );
            }
        }

        let meta_y = top_y + px(title_line_h + ((if compact { 2.0 } else { 3.0 }) * zoom).max(2.0));
        paint_text(
            window,
            cx,
            &format_step_model_line(step),
            point(node_bounds.left() + px(pad_left), meta_y),
            TextStyle {
                size: meta_size,
                color: fade(theme.fg_dim, opacity),
                mono: true,
                weight: FontWeight::NORMAL,
            },
        );

        let footer_line_h = footer_size * 1.25;
        let min_footer_y = meta_y + px(meta_size * 1.25 + 1.5);
        let max_footer_y = node_bounds.bottom() - px(pad_bottom + footer_line_h);
        let footer_y = if max_footer_y >= min_footer_y {
            max_footer_y
        } else {
            node_bounds.bottom() - px(6.0 + footer_line_h)
        };
        let (footer_text, footer_color) = if has_runs {
            match sr {
                Some(run) if run.waiting_approval => (
                    format!(
                        "Approval: {}",
                        run.approval_tool
                            .as_deref()
                            .filter(|tool| !tool.is_empty())
                            .unwrap_or("input")
                    ),
                    theme.warn,
                ),
                _ => (
                    step_status_label(status).to_string(),
                    status_color(&theme, status),
                ),
            }
        } else {
            let (label, color) = match step.kind {
                WorkflowStepKind::Gate => ("GATE", theme.warn),
                WorkflowStepKind::Signoff => ("SIGN-OFF", theme.accent),
                WorkflowStepKind::Agent => {
                    if step.review_config.is_some() {
                        ("REVIEW", theme.accent)
                    } else {
                        ("AGENT", theme.fg_faint)
                    }
                }
            };
            (label.to_string(), color)
        };
        paint_text(
            window,
            cx,
            &footer_text,
            point(node_bounds.left() + px(pad_left), footer_y),
            TextStyle {
                size: footer_size.max(6.5),
                color: fade(footer_color, opacity),
                mono: false,
                weight: FontWeight::MEDIUM,
            },
        );

        // Right-aligned badges: tokens, then worktree pill.
        let mut right_x = node_bounds.right() - px(pad_left);
        if let Some(run) = sr {
            if run.usage.total_tokens > 0 {
                let text = format!("{} tok", format_tokens_compact(run.usage.total_tokens));
                let color = fade(theme.fg_faint, opacity);
                let width = measure_text(
                    window,
                    &text,
                    footer_size,
                    color,
                    true,
                    FontWeight::NORMAL,
                );
                right_x -= width;
                paint_text(
                    window,
                    cx,
                    &text,
                    point(right_x, footer_y),
                    TextStyle {
                        size: footer_size,
                        color,
                        mono: true,
                        weight: FontWeight::NORMAL,
                    },
                );
                right_x -= px(4.0 * zoom);
            }
        }
        if step.kind == WorkflowStepKind::Agent
            && step.workspace_mode == WorkflowWorkspaceMode::Worktree
        {
            let (wt_text, wt_color) = match sr.and_then(|run| run.worktree.as_ref()) {
                Some(wt) if wt.merged => ("merged", theme.ok),
                Some(wt) if wt.cleaned => ("wt clean", theme.fg_faint),
                Some(_) => ("worktree", theme.accent),
                None => ("worktree", theme.fg_faint),
            };
            let pill_size = (footer_size * 0.95).max(6.5);
            let text_color = fade(wt_color, opacity);
            let text_w = measure_text(
                window,
                wt_text,
                pill_size,
                text_color,
                true,
                FontWeight::MEDIUM,
            );
            let pill_w = text_w + px(8.0 * zoom);
            let pill_h = px(pill_size * 1.5);
            let pill_x = right_x - pill_w;
            let pill_bounds = Bounds::new(
                point(pill_x, footer_y - px(pill_size * 0.08)),
                size(pill_w, pill_h),
            );
            window.paint_quad(
                fill(pill_bounds, fade(wt_color, 0.14).to_hsla())
                    .corner_radii(px(3.0 * zoom)),
            );
            paint_text(
                window,
                cx,
                wt_text,
                point(pill_x + px(4.0 * zoom), footer_y + px(pill_size * 0.06)),
                TextStyle {
                    size: pill_size,
                    color: text_color,
                    mono: true,
                    weight: FontWeight::MEDIUM,
                },
            );
        }
    });
}

fn draw_nodes(
    transform: &CanvasTransform,
    snapshot: &PaintSnapshot,
    window: &mut Window,
    cx: &mut App,
) {
    for (idx, node) in snapshot.layout.nodes.iter().enumerate() {
        paint_node(transform, snapshot, window, cx, idx, node);
    }
}

