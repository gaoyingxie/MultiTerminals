//! Pure viewport/transform state for the Workflows canvas: pan, wheel zoom,
//! fit math, drag threshold, hit testing and edge styling state. Kept free of
//! GPUI so it can be unit-tested headless.

use mt_plugin_workflows::types::WorkflowStepStatus;

use crate::flowchart::{clamp_zoom, ContentBounds, FlowchartLayout, DRAG_THRESHOLD_PX};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeState {
    Idle,
    Done,
    Active,
    Gate,
    Failed,
}

/// Port of `edgeStateClass` from `flowchart.ts`.
pub fn edge_state(
    from_status: Option<WorkflowStepStatus>,
    to_status: Option<WorkflowStepStatus>,
) -> EdgeState {
    if matches!(
        to_status,
        Some(WorkflowStepStatus::Running | WorkflowStepStatus::Ready)
    ) {
        return EdgeState::Active;
    }
    if to_status == Some(WorkflowStepStatus::WaitingGate) {
        return EdgeState::Gate;
    }
    if to_status == Some(WorkflowStepStatus::Failed)
        || from_status == Some(WorkflowStepStatus::Failed)
    {
        return EdgeState::Failed;
    }
    if from_status == Some(WorkflowStepStatus::Completed) {
        return EdgeState::Done;
    }
    EdgeState::Idle
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragState {
    pub start_x: f32,
    pub start_y: f32,
    pub pan_x: f32,
    pub pan_y: f32,
    pub dragged: bool,
}

impl DragState {
    pub fn new(x: f32, y: f32, pan_x: f32, pan_y: f32) -> Self {
        Self {
            start_x: x,
            start_y: y,
            pan_x,
            pan_y,
            dragged: false,
        }
    }

    /// Returns the new pan offset once the drag crosses the threshold, or `None`
    /// while the pointer is still inside the click slop.
    pub fn update(&mut self, x: f32, y: f32, threshold: f32) -> Option<(f32, f32)> {
        let dx = x - self.start_x;
        let dy = y - self.start_y;
        if !self.dragged && (dx * dx + dy * dy).sqrt() >= threshold {
            self.dragged = true;
        }
        if self.dragged {
            Some((self.pan_x + dx, self.pan_y + dy))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowViewport {
    pub zoom: f32,
    pub pan_x: f32,
    pub pan_y: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub layout_width: f32,
    pub layout_height: f32,
    pub content_bounds: Option<ContentBounds>,
    pub auto_fit: bool,
    pub user_overrode_zoom: bool,
    pub drag: Option<DragState>,
}

impl WorkflowViewport {
    pub fn new(auto_fit: bool) -> Self {
        Self {
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            viewport_width: 0.0,
            viewport_height: 0.0,
            layout_width: 0.0,
            layout_height: 0.0,
            content_bounds: None,
            auto_fit,
            // Mirrors flowchart.ts: `userOverrodeZoom = !autoFit`.
            user_overrode_zoom: !auto_fit,
            drag: None,
        }
    }

    pub fn set_layout_size(&mut self, width: f32, height: f32) {
        self.layout_width = width;
        self.layout_height = height;
        self.content_bounds = None;
        if self.auto_fit
            && !self.user_overrode_zoom
            && width > 0.0
            && self.viewport_width > 0.0
            && self.viewport_height > 0.0
        {
            self.fit();
        }
    }

    /// Update layout dimensions AND tight content bounds from a computed
    /// [`FlowchartLayout`] so fit/centering frames actual nodes and bounce arcs.
    pub fn set_layout(&mut self, layout: &FlowchartLayout) {
        self.layout_width = layout.width as f32;
        self.layout_height = layout.height as f32;
        self.content_bounds = layout.content_bounds();
        if self.auto_fit
            && !self.user_overrode_zoom
            && self.layout_width > 0.0
            && self.viewport_width > 0.0
            && self.viewport_height > 0.0
        {
            self.fit();
        }
    }

    pub fn set_viewport_size(&mut self, width: f32, height: f32) {
        self.viewport_width = width;
        self.viewport_height = height;
        if self.auto_fit
            && !self.user_overrode_zoom
            && self.layout_width > 0.0
            && width > 0.0
            && height > 0.0
        {
            self.fit();
        }
    }

    /// Port of `computeFitScale`: leave breathing room, never above 100%,
    /// never below 55%, then clamp to the zoom range. When `content_bounds` is
    /// populated, fit the actual node/bounce bounding box so single-row DAGs
    /// use readable zoom (~75–100%) instead of shrinking for outer padding.
    pub fn compute_fit_zoom(&self) -> f32 {
        let (content_w, content_h, pad_w, pad_h) = match self.content_bounds {
            Some(bounds) if bounds.width() > 0.0 => (bounds.width(), bounds.height(), 20.0, 56.0),
            _ => (self.layout_width, self.layout_height, 20.0, 20.0),
        };
        let avail_w = self.viewport_width - pad_w;
        let avail_h = self.viewport_height - pad_h;
        if avail_w <= 40.0 || content_w <= 0.0 {
            return 1.0;
        }
        let scale_w = avail_w / content_w;
        let scale_h = if avail_h > 80.0 && content_h > 0.0 {
            avail_h / content_h
        } else {
            1.0
        };
        clamp_zoom(0.55_f32.max(1.0_f32.min(scale_w).min(scale_h)))
    }

    pub fn fit(&mut self) {
        self.user_overrode_zoom = false;
        let z = self.compute_fit_zoom();
        self.apply_zoom(z, None, false);
        self.center_content();
    }

    fn center_content(&mut self) {
        if self.viewport_width <= 0.0 || self.layout_width <= 0.0 {
            return;
        }
        if let Some(bounds) = self.content_bounds {
            if bounds.width() > 0.0 && bounds.height() > 0.0 {
                let scaled_w = bounds.width() * self.zoom;
                let scaled_h = bounds.height() * self.zoom;
                let target_left = (self.viewport_width - scaled_w) / 2.0;
                // Usable vertical band clears the top-right toolbar (~44px) and
                // bottom-left hint (~22px). For compact 1-row pipelines, use an
                // optical center (~45%) so the graph sits in the visual middle
                // rather than sinking into the lower half of the window.
                let usable_top = if self.viewport_height > 140.0 { 44.0 } else { 8.0 };
                let usable_bottom = if self.viewport_height > 140.0 { 22.0 } else { 8.0 };
                let usable_h = (self.viewport_height - usable_top - usable_bottom).max(scaled_h);
                let vertical_bias = if scaled_h < usable_h * 0.45 { 0.45 } else { 0.5 };
                let target_top = usable_top + (usable_h - scaled_h) * vertical_bias;
                self.pan_x = target_left - bounds.min_x * self.zoom;
                self.pan_y = target_top - bounds.min_y * self.zoom;
                return;
            }
        }
        self.pan_x = (self.viewport_width - self.layout_width * self.zoom) / 2.0;
        self.pan_y = (self.viewport_height - self.layout_height * self.zoom) / 2.0;
    }

    /// Apply a zoom, optionally keeping the world point under `anchor` (viewport
    /// relative px) fixed on screen. Returns true when the zoom actually changed.
    pub fn apply_zoom(
        &mut self,
        next: f32,
        anchor: Option<(f32, f32)>,
        from_user: bool,
    ) -> bool {
        let prev_zoom = self.zoom;
        let clamped = clamp_zoom(next);
        if from_user {
            self.user_overrode_zoom = true;
        }
        if let Some((ax, ay)) = anchor {
            let world_x = (ax - self.pan_x) / prev_zoom;
            let world_y = (ay - self.pan_y) / prev_zoom;
            self.pan_x = ax - world_x * clamped;
            self.pan_y = ay - world_y * clamped;
        }
        self.zoom = clamped;
        (clamped - prev_zoom).abs() > 0.0001
    }

    pub fn zoom_in(&mut self) -> bool {
        self.apply_zoom(self.zoom + 0.15, None, true)
    }

    pub fn zoom_out(&mut self) -> bool {
        self.apply_zoom(self.zoom - 0.15, None, true)
    }

    pub fn reset_100(&mut self) -> bool {
        self.apply_zoom(1.0, None, true)
    }

    /// Wheel zoom toward the cursor using GPUI's `ScrollEvent.delta.y` sign.
    /// GPUI Windows maps `WM_MOUSEWHEEL` positive `WHEEL_DELTA` (wheel up, away
    /// from the user) to positive `y`, and wheel down to negative `y`; both
    /// `ScrollDelta::Lines` and `ScrollDelta::Pixels` follow that convention.
    /// Desktop canvas intuition: wheel up zooms in, wheel down zooms out.
    /// Lines are normalized ×18, deltas clamp to ±180 and the factor is
    /// `1.0014^(delta)`.
    pub fn zoom_by_wheel(&mut self, delta_y: f32, is_lines: bool, cursor: (f32, f32)) -> bool {
        if delta_y.abs() < 0.5 {
            return false;
        }
        let raw = if is_lines { delta_y * 18.0 } else { delta_y };
        let clamped_delta = raw.clamp(-180.0, 180.0);
        let factor = 1.0014_f32.powf(clamped_delta);
        self.apply_zoom(self.zoom * factor, Some(cursor), true)
    }

    /// Double-click empty canvas: toggle between Fit and 100%.
    pub fn toggle_fit_100(&mut self, cursor: (f32, f32)) -> bool {
        let target = if (self.zoom - 1.0).abs() < 0.05 {
            self.compute_fit_zoom()
        } else {
            1.0
        };
        self.apply_zoom(target, Some(cursor), true)
    }

    pub fn begin_drag(&mut self, x: f32, y: f32) {
        self.drag = Some(DragState::new(x, y, self.pan_x, self.pan_y));
    }

    /// Update an active drag. Returns true when the canvas is being panned.
    pub fn drag_to(&mut self, x: f32, y: f32) -> bool {
        let Some(drag) = self.drag.as_mut() else {
            return false;
        };
        if let Some((pan_x, pan_y)) = drag.update(x, y, DRAG_THRESHOLD_PX) {
            self.pan_x = pan_x;
            self.pan_y = pan_y;
            true
        } else {
            false
        }
    }

    /// End a drag; returns true if the pointer actually panned (so the caller
    /// suppresses the trailing node click).
    pub fn end_drag(&mut self) -> bool {
        self.drag.take().is_some_and(|drag| drag.dragged)
    }

    pub fn is_dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|drag| drag.dragged)
    }

    pub fn screen_to_world(&self, rel_x: f32, rel_y: f32) -> (f32, f32) {
        (
            (rel_x - self.pan_x) / self.zoom,
            (rel_y - self.pan_y) / self.zoom,
        )
    }

    pub fn world_to_screen(&self, world_x: f32, world_y: f32) -> (f32, f32) {
        (
            self.pan_x + world_x * self.zoom,
            self.pan_y + world_y * self.zoom,
        )
    }

    /// Topmost node (last painted) containing the viewport-relative point.
    pub fn node_at(&self, layout: &FlowchartLayout, rel_x: f32, rel_y: f32) -> Option<usize> {
        let (world_x, world_y) = self.screen_to_world(rel_x, rel_y);
        let wx = world_x as f64;
        let wy = world_y as f64;
        layout.nodes.iter().enumerate().rev().find_map(|(idx, node)| {
            let hit = wx >= node.x
                && wx <= node.x + node.width
                && wy >= node.y
                && wy <= node.y + node.height;
            hit.then_some(idx)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flowchart::compute_flowchart_layout;
    use crate::model::compute_pipeline_columns;
    use mt_plugin_workflows::types::{
        WorkflowStepKind, WorkflowStepSpec, WorkflowWorkspaceMode,
    };

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-3, "expected {b}, got {a}");
    }

    fn steps() -> Vec<WorkflowStepSpec> {
        let make = |id: &str, deps: &[&str]| WorkflowStepSpec {
            id: id.to_string(),
            title: id.to_string(),
            kind: WorkflowStepKind::Agent,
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
        };
        vec![make("a", &[]), make("b", &["a"])]
    }

    #[test]
    fn auto_fit_applies_until_user_zooms_and_resize_refits_after_fit() {
        let mut vp = WorkflowViewport::new(true);
        let layout = compute_flowchart_layout(&steps(), false);
        vp.set_layout_size(layout.width as f32, layout.height as f32);
        // No viewport yet: no fit / centering.
        assert_eq!(vp.zoom, 1.0);
        assert!(!vp.user_overrode_zoom);

        vp.set_viewport_size(400.0, 300.0);
        let fit = vp.compute_fit_zoom();
        approx(vp.zoom, fit);
        assert!(vp.zoom < 1.0);
        assert!(vp.zoom >= 0.55);
        // Content is centered horizontally after fit.
        let expected_pan_x = (400.0 - layout.width as f32 * vp.zoom) / 2.0;
        approx(vp.pan_x, expected_pan_x);

        // Manual zoom moves the viewport once; later resizes stop auto-fitting.
        let zoom_before = vp.zoom;
        assert!(vp.zoom_in());
        assert!(vp.user_overrode_zoom);
        assert!(vp.zoom > zoom_before);
        let manual_zoom = vp.zoom;
        vp.set_viewport_size(1400.0, 900.0);
        approx(vp.zoom, manual_zoom);

        // Fit resets the override flag so resize tracks the viewport again.
        vp.fit();
        assert!(!vp.user_overrode_zoom);
        let fit_wide = vp.zoom;
        vp.set_viewport_size(400.0, 300.0);
        assert!(vp.zoom < fit_wide);
    }

    #[test]
    fn auto_fit_false_starts_as_if_user_overrode() {
        let mut vp = WorkflowViewport::new(false);
        vp.set_layout_size(1000.0, 500.0);
        vp.set_viewport_size(600.0, 400.0);
        assert_eq!(vp.zoom, 1.0);
        assert!(vp.user_overrode_zoom);
        assert_eq!(vp.pan_x, 0.0);
    }

    #[test]
    fn fit_zoom_edge_cases() {
        let mut vp = WorkflowViewport::new(false);
        vp.set_viewport_size(20.0, 400.0);
        vp.set_layout_size(1000.0, 500.0);
        assert_eq!(vp.compute_fit_zoom(), 1.0); // availW <= 40

        vp.set_viewport_size(120.0, 400.0);
        approx(vp.compute_fit_zoom(), 0.55); // floor is 55%

        vp.set_viewport_size(4000.0, 4000.0);
        vp.set_layout_size(500.0, 200.0);
        assert_eq!(vp.compute_fit_zoom(), 1.0); // never above 100%

        let mut vp = WorkflowViewport::new(false);
        vp.set_viewport_size(1200.0, 800.0);
        vp.set_layout_size(1200.0, 400.0);
        approx(vp.compute_fit_zoom(), 0.983); // (1200-20)/1200 = 0.9833 rounded
    }

    #[test]
    fn anchored_zoom_keeps_cursor_world_point_fixed() {
        let mut vp = WorkflowViewport::new(false);
        vp.set_viewport_size(800.0, 600.0);
        let anchor = (200.0_f32, 150.0_f32);
        let (world_before_x, world_before_y) = vp.screen_to_world(anchor.0, anchor.1);
        assert!(vp.apply_zoom(2.0, Some(anchor), true));
        approx(vp.zoom, 2.0);
        let (world_after_x, world_after_y) = vp.screen_to_world(anchor.0, anchor.1);
        approx(world_after_x, world_before_x);
        approx(world_after_y, world_before_y);
        let (screen_x, screen_y) = vp.world_to_screen(world_before_x, world_before_y);
        approx(screen_x, anchor.0);
        approx(screen_y, anchor.1);
    }

    #[test]
    fn wheel_zoom_up_zooms_in_and_down_zooms_out_with_fixed_anchor() {
        // GPUI Windows `ScrollWheelEvent` (gpui_platform_windows events.rs):
        // WM_MOUSEWHEEL computes
        // `wheel_distance = signed_hiword / WHEEL_DELTA * wheel_scroll_lines`,
        // so wheel up/away from the user (positive WHEEL_DELTA) gives
        // delta.y > 0.0, and wheel down/toward the user gives delta.y < 0.0.
        // That is the opposite of web WheelEvent.deltaY (positive = scroll
        // down). Desktop canvas intuition: wheel up zooms in, wheel down out.
        let anchor = (200.0_f32, 150.0_f32);
        for (delta, is_lines) in [(3.0_f32, true), (30.0_f32, false)] {
            let mut vp = WorkflowViewport::new(false);
            vp.set_viewport_size(800.0, 600.0);
            let (wx_before, wy_before) = vp.screen_to_world(anchor.0, anchor.1);

            // Wheel up (GPUI positive y) zooms in, cursor world point fixed.
            assert!(vp.zoom_by_wheel(delta, is_lines, anchor));
            assert!(vp.zoom > 1.0, "wheel up should zoom in, got {}", vp.zoom);
            let (wx, wy) = vp.screen_to_world(anchor.0, anchor.1);
            approx(wx, wx_before);
            approx(wy, wy_before);
            approx(vp.pan_x + wx_before * vp.zoom, anchor.0);
            approx(vp.pan_y + wy_before * vp.zoom, anchor.1);

            // Wheel down (GPUI negative y) zooms out, same anchor fixed.
            let zoomed_in = vp.zoom;
            assert!(vp.zoom_by_wheel(-delta, is_lines, anchor));
            assert!(
                vp.zoom < zoomed_in,
                "wheel down should zoom out, got {} from {zoomed_in}",
                vp.zoom
            );
            let (wx, wy) = vp.screen_to_world(anchor.0, anchor.1);
            approx(wx, wx_before);
            approx(wy, wy_before);
            approx(vp.pan_x + wx_before * vp.zoom, anchor.0);
            approx(vp.pan_y + wy_before * vp.zoom, anchor.1);
        }
    }

    #[test]
    fn wheel_zoom_direction_clamps_and_ignores_micro_deltas() {
        let mut vp = WorkflowViewport::new(false);
        vp.set_viewport_size(800.0, 600.0);
        assert!(!vp.zoom_by_wheel(0.2, false, (100.0, 100.0)));
        assert_eq!(vp.zoom, 1.0);

        // Positive (wheel up) zooms in; the anchor stays fixed.
        assert!(vp.zoom_by_wheel(10.0, true, (100.0, 100.0)));
        assert!(vp.zoom > 1.0);
        assert!(vp.zoom < 2.2);
        let (wx, wy) = vp.screen_to_world(100.0, 100.0);
        approx(vp.pan_x + wx * vp.zoom, 100.0);
        approx(vp.pan_y + wy * vp.zoom, 100.0);
        // Huge positive deltas clamp at MAX_ZOOM.
        for _ in 0..10 {
            vp.zoom_by_wheel(180.0, false, (100.0, 100.0));
        }
        approx(vp.zoom, clamp_zoom(2.2));
        // Negative (wheel down) zooms out and clamps at MIN_ZOOM.
        for _ in 0..20 {
            vp.zoom_by_wheel(-180.0, false, (100.0, 100.0));
        }
        assert_eq!(vp.zoom, clamp_zoom(0.5));
    }

    #[test]
    fn zoom_buttons_step_by_point_one_five_and_reset() {
        let mut vp = WorkflowViewport::new(false);
        assert!(vp.zoom_in());
        approx(vp.zoom, 1.15);
        vp.zoom_in();
        approx(vp.zoom, 1.3);
        vp.zoom_out();
        approx(vp.zoom, 1.15);
        vp.reset_100();
        approx(vp.zoom, 1.0);
        assert!(vp.user_overrode_zoom);
        // Clamping still applies to button stepping.
        for _ in 0..20 {
            vp.zoom_out();
        }
        approx(vp.zoom, MIN_ZOOM_FOR_TEST);
    }

    const MIN_ZOOM_FOR_TEST: f32 = 0.5;

    #[test]
    fn double_click_toggles_between_fit_and_100() {
        let mut vp = WorkflowViewport::new(true);
        vp.set_layout_size(2000.0, 1000.0);
        vp.set_viewport_size(800.0, 600.0);
        let fit = vp.zoom;
        assert!(fit < 1.0);

        // Double-click at 100% -> Fit.
        vp.reset_100();
        approx(vp.zoom, 1.0);
        vp.toggle_fit_100((400.0, 300.0));
        approx(vp.zoom, fit);

        // Double-click away from 100% -> 100%.
        vp.toggle_fit_100((400.0, 300.0));
        approx(vp.zoom, 1.0);
        assert!(vp.user_overrode_zoom);
    }

    #[test]
    fn drag_threshold_is_five_px_and_pan_tracks_pointer() {
        let mut vp = WorkflowViewport::new(false);
        vp.begin_drag(100.0, 100.0);
        assert!(!vp.drag_to(102.0, 103.0)); // hypot ~3.6 < 5
        assert!(!vp.is_dragging());
        assert_eq!((vp.pan_x, vp.pan_y), (0.0, 0.0));

        assert!(vp.drag_to(106.0, 100.0)); // exactly 5 px drags
        assert!(vp.is_dragging());
        assert_eq!((vp.pan_x, vp.pan_y), (6.0, 0.0));
        assert!(vp.drag_to(80.0, 130.0));
        assert_eq!((vp.pan_x, vp.pan_y), (-20.0, 30.0));
        assert!(vp.end_drag());
        assert!(!vp.is_dragging());
        assert!(vp.drag.is_none());

        // A plain click (sub-threshold) is not a pan.
        vp.begin_drag(10.0, 10.0);
        assert!(!vp.drag_to(11.0, 11.0));
        assert!(!vp.end_drag());
        assert_eq!((vp.pan_x, vp.pan_y), (-20.0, 30.0));
    }

    #[test]
    fn hit_testing_respects_pan_and_zoom() {
        let layout = compute_flowchart_layout(&steps(), false);
        let first = &layout.nodes[0];
        let mut vp = WorkflowViewport::new(true);
        vp.set_layout_size(layout.width as f32, layout.height as f32);
        vp.set_viewport_size(600.0, 400.0);

        let center_x = (first.x + first.width / 2.0) as f32;
        let center_y = (first.y + first.height / 2.0) as f32;
        let (sx, sy) = vp.world_to_screen(center_x, center_y);
        assert_eq!(
            vp.node_at(&layout, sx, sy).map(|i| layout.nodes[i].step.id.as_str()),
            Some("a")
        );
        // Far outside any node.
        assert_eq!(vp.node_at(&layout, 10_000.0, 10_000.0), None);
        // Just outside the node's top-left corner.
        let (out_x, out_y) = vp.world_to_screen(first.x as f32 - 1.0, first.y as f32 - 1.0);
        assert_eq!(vp.node_at(&layout, out_x, out_y), None);

        // Pan shifts the hit target.
        vp.pan_x += 500.0;
        vp.pan_y -= 500.0;
        assert_eq!(vp.node_at(&layout, sx, sy), None);
        let (sx2, sy2) = vp.world_to_screen(center_x, center_y);
        assert_eq!(
            vp.node_at(&layout, sx2, sy2).map(|i| layout.nodes[i].step.id.as_str()),
            Some("a")
        );
    }

    #[test]
    fn pipeline_columns_still_work_for_viewport_fixture() {
        let cols = compute_pipeline_columns(&steps());
        assert_eq!(cols.len(), 2);
    }

    #[test]
    fn edge_state_matches_ts_priority() {
        use WorkflowStepStatus::*;
        assert_eq!(edge_state(None, Some(Running)), EdgeState::Active);
        assert_eq!(edge_state(None, Some(Ready)), EdgeState::Active);
        assert_eq!(edge_state(Some(Completed), Some(WaitingGate)), EdgeState::Gate);
        assert_eq!(edge_state(None, Some(Failed)), EdgeState::Failed);
        assert_eq!(edge_state(Some(Failed), Some(WaitingGate)), EdgeState::Gate);
        assert_eq!(edge_state(Some(Failed), Some(Completed)), EdgeState::Failed);
        assert_eq!(edge_state(Some(Completed), Some(Pending)), EdgeState::Done);
        assert_eq!(edge_state(Some(Pending), None), EdgeState::Idle);
        assert_eq!(edge_state(None, None), EdgeState::Idle);
    }

    #[test]
    fn single_row_three_node_pipeline_centers_vertically_at_readable_zoom() {
        let make = |id: &str, deps: &[&str], kind: WorkflowStepKind| WorkflowStepSpec {
            id: id.to_string(),
            title: id.to_string(),
            kind,
            deps: deps.iter().map(|d| d.to_string()).collect(),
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
        };
        let pipeline = vec![
            make("plan", &[], WorkflowStepKind::Agent),
            make("gate", &["plan"], WorkflowStepKind::Gate),
            make("signoff", &["gate"], WorkflowStepKind::Signoff),
        ];
        let layout = compute_flowchart_layout(&pipeline, false);
        let bounds = layout.content_bounds().expect("content bounds");
        assert!(bounds.width() < layout.width as f32);

        let mut vp = WorkflowViewport::new(true);
        vp.set_layout(&layout);
        // 540x680 canvas (typical 1296px window with sidebar + inspector)
        vp.set_viewport_size(540.0, 680.0);
        assert!(
            vp.zoom >= 0.75 && vp.zoom <= 1.0,
            "expected readable zoom 75-100%, got {}",
            vp.zoom
        );
        // Check vertical center of the rendered pipeline sits cleanly near the
        // middle (between 35% and 52% of canvas height, never low in void).
        let (_, top_screen) = vp.world_to_screen(bounds.min_x, bounds.min_y);
        let (_, bot_screen) = vp.world_to_screen(bounds.max_x, bounds.max_y);
        let mid_ratio = ((top_screen + bot_screen) * 0.5) / 680.0;
        assert!(
            (0.35..=0.52).contains(&mid_ratio),
            "expected optical vertical centering (0.35..0.52), got {mid_ratio}"
        );

        // Wide canvas (e.g. collapsed sidebar/inspector): fits at full 100%.
        vp.set_viewport_size(760.0, 680.0);
        approx(vp.zoom, 1.0);
    }
}
