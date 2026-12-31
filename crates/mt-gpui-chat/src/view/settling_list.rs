//! Same-frame settling wrapper around `gpui::List` for the chat timeline.
//!
//! Why this exists:
//! When the reader scrolls upward into a previously unmeasured (or still-parsing)
//! tall message, `gpui::List`'s wheel step computes `scroll_top` against the
//! 98px height hint, overshooting to the top of the message (or skipping over it).
//! If we only compensate in a sibling `canvas::prepaint` *after* `List::prepaint`,
//! `List::paint` draws one full frame at the wrong position before the next frame
//! snaps back (visible 1-frame flash-jump).
//!
//! `SettlingTimelineList` solves this in two coordinated layers:
//! 1. **Same-frame settling loop (`prepaint`)**: runs `List::prepaint`, resolves
//!    `PendingUpwardAnchor`, and if `scroll_to(...)` adjusted the anchor, re-runs
//!    `List::request_layout` + `List::prepaint` inside the *same* frame
//!    (`<= MAX_SETTLE_PASSES`) before `paint()` ever executes — so every single
//!    frame painted on screen lands at the exact compensated offset.
//! 2. **Capture-phase vertical wheel handling (`paint`)**: intercepts vertical
//!    wheel events inside the list bounds, coalesces same-frame deltas, avoids
//!    letting `List::paint` jump into unmeasured or `is_parsing()` rows using
//!    the 98px hint, and preserves horizontal scrolling and non-list wheel targets.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    px, AnyElement, App, Bounds, DispatchPhase, Element, ElementId, GlobalElementId, Hitbox,
    HitboxBehavior, InspectorElementId, LayoutId, List, ListOffset, ListPrepaintState, ListState,
    Pixels, ScrollEvent, Styled, Window,
};

use super::timeline_scroll::{
    apply_vertical_wheel_step, resolve_pending_upward_anchor, PendingUpwardAnchor,
};

const MAX_SETTLE_PASSES: usize = 6;

type RenderItemFactory = Box<dyn FnMut(usize, &mut Window, &mut App) -> AnyElement + 'static>;
type ReadyFn = Box<dyn Fn(usize, &App) -> bool + 'static>;
type PrewarmFn = Box<dyn FnMut(&mut Window, &mut App) + 'static>;
type WheelNotifyFn = Box<dyn Fn(bool, f32, Option<(usize, f32, f32)>, &mut App) + 'static>;

pub(super) struct SettlingTimelineList {
    list_state: ListState,
    list: List,
    render_factory: Rc<std::cell::RefCell<RenderItemFactory>>,
    pending_upward: Rc<Cell<Option<PendingUpwardAnchor>>>,
    suppress_wheel: Rc<Cell<bool>>,
    is_row_ready: Rc<ReadyFn>,
    prewarm_above: Option<PrewarmFn>,
    compensated_flag: Rc<Cell<bool>>,
    on_wheel_applied: Rc<WheelNotifyFn>,
}

impl SettlingTimelineList {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        list_state: ListState,
        render_item: impl FnMut(usize, &mut Window, &mut App) -> AnyElement + 'static,
        pending_upward: Rc<Cell<Option<PendingUpwardAnchor>>>,
        suppress_wheel: Rc<Cell<bool>>,
        is_row_ready: impl Fn(usize, &App) -> bool + 'static,
        prewarm_above: impl FnMut(&mut Window, &mut App) + 'static,
        compensated_flag: Rc<Cell<bool>>,
        on_wheel_applied: impl Fn(bool, f32, Option<(usize, f32, f32)>, &mut App) + 'static,
    ) -> Self {
        let factory: Rc<std::cell::RefCell<RenderItemFactory>> =
            Rc::new(std::cell::RefCell::new(Box::new(render_item)));
        let list = Self::build_list(list_state.clone(), factory.clone());
        Self {
            list_state,
            list,
            render_factory: factory,
            pending_upward,
            suppress_wheel,
            is_row_ready: Rc::new(Box::new(is_row_ready)),
            prewarm_above: Some(Box::new(prewarm_above)),
            compensated_flag,
            on_wheel_applied: Rc::new(Box::new(on_wheel_applied)),
        }
    }

    fn build_list(
        list_state: ListState,
        factory: Rc<std::cell::RefCell<RenderItemFactory>>,
    ) -> List {
        gpui::list(list_state, move |ix, window, cx| {
            (factory.borrow_mut())(ix, window, cx)
        })
        .flex_1()
        .min_h_0()
    }
}

pub(super) struct SettlingListPrepaintState {
    inner: ListPrepaintState,
    hitbox: Hitbox,
}

impl Element for SettlingTimelineList {
    type RequestLayoutState = ();
    type PrepaintState = SettlingListPrepaintState;
    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.list.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        // Prewarm the 1-2 rows directly above `scroll_top.item_ix` so >4KB async markdown
        // begins parsing even while reading deep inside a tall message (offset >= 1600px).
        let mut compensated_any = false;
        let mut last_prepaint = None;

        for pass in 0..MAX_SETTLE_PASSES {
            if let Some(prewarm) = self.prewarm_above.as_mut() {
                prewarm(window, cx);
            }
            if pass > 0 {
                // Rebuild the inner `List` handle for a fresh prepaint pass at the newly
                // compensated `ListOffset`, keeping the exact same `bounds`.
                self.list = Self::build_list(self.list_state.clone(), self.render_factory.clone());
                let (_, req) = self.list.request_layout(id, inspector_id, window, cx);
                *request_layout = req;
            }

            let prepaint =
                self.list
                    .prepaint(id, inspector_id, bounds, request_layout, window, cx);

            // Re-run prewarm if we handed off `pending_upward` to an even earlier row
            // (e.g. short row 10 handed off 2px remainder to cold row 9), so `is_row_ready(9)`
            // sees whether row 9 is parsing before we decide to scroll to `(9, 0px)`.
            if let Some(prewarm) = self.prewarm_above.as_mut() {
                prewarm(window, cx);
            }

            let adjusted = resolve_pending_upward_anchor(
                &self.list_state,
                &self.pending_upward,
                |row| (self.is_row_ready)(row, cx),
            );
            last_prepaint = Some(prepaint);

            if adjusted {
                compensated_any = true;
                if pass + 1 < MAX_SETTLE_PASSES {
                    continue;
                }
            }
            // Safety net: if `pending_upward` is still armed because `pending.row` was
            // just created by `prepaint` and turned out to be `is_parsing() == true`
            // (not ready yet), NEVER paint the frame parked at `(pending.row, 0px)` —
            // park cleanly at `(pending.row + 1, 0px)` and re-prepaint so `paint()`
            // shows zero blank-top flash while background parsing finishes.
            if let Some(pending) = self.pending_upward.get() {
                let top = self.list_state.logical_scroll_top();
                if top.item_ix == pending.row
                    && f32::from(top.offset_in_item) <= 0.5
                    && !(self.is_row_ready)(pending.row, cx)
                    && pending.row + 1 < self.list_state.item_count()
                {
                    self.list_state.scroll_to(ListOffset {
                        item_ix: pending.row + 1,
                        offset_in_item: gpui::px(0.),
                    });
                    compensated_any = true;
                    if pass + 1 < MAX_SETTLE_PASSES {
                        continue;
                    }
                }
            }
            break;
        }
        self.compensated_flag.set(compensated_any);
        let inner = match last_prepaint {
            Some(state) => state,
            None => self
                .list
                .prepaint(id, inspector_id, bounds, request_layout, window, cx),
        };
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        SettlingListPrepaintState { inner, hitbox }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let hitbox_id = prepaint.hitbox.id;
        let list_state = self.list_state.clone();
        let pending_upward = self.pending_upward.clone();
        let suppress_wheel = self.suppress_wheel.clone();
        let is_row_ready = self.is_row_ready.clone();
        let on_wheel_applied = self.on_wheel_applied.clone();
        let current_view = window.current_view();

        // Register our vertical wheel handler in Capture phase BEFORE `self.list.paint`
        // registers GPUI's Bubble-phase scroll handler. We only claim purely/primarily
        // vertical wheel events inside the list hitbox so horizontal scrollers (code blocks,
        // tables) and external targets (composer, dropdowns, popovers) remain untouched.
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !bounds.contains(&event.position) {
                return;
            }
            if !hitbox_id.is_hovered(window) && !hitbox_id.should_handle_scroll(window) {
                return;
            }
            if suppress_wheel.get() {
                cx.stop_propagation();
                return;
            }
            let pixel_delta = event.delta.pixel_delta(px(20.));
            let dy = f32::from(pixel_delta.y);
            let dx = f32::from(pixel_delta.x);
            // Ignore horizontal-only or horizontal-dominant gestures (e.g. Shift+Wheel or
            // horizontal trackpad pan inside wide code blocks / tables).
            if dy == 0.0 || dx.abs() > dy.abs() {
                return;
            }

            let top = list_state.logical_scroll_top();
            let pre = Some((
                top.item_ix,
                f32::from(top.offset_in_item),
                -f32::from(list_state.scroll_px_offset_for_scrollbar().y),
            ));

            apply_vertical_wheel_step(
                &list_state,
                &pending_upward,
                dy,
                |row| is_row_ready(row, cx),
            );

            // Prevent `gpui::List::paint`'s Bubble listener from applying a second
            // hint-based scroll step on the same event.
            cx.stop_propagation();
            on_wheel_applied(dy > 0.0, dy.abs(), pre, cx);
            cx.notify(current_view);
        });

        self.list
            .paint(id, inspector_id, bounds, request_layout, &mut prepaint.inner, window, cx);
    }
}

/// Ensures `scroll_top` stays parked on a valid row if `list.scroll_to` is ever called
/// with an out-of-range index.
#[allow(dead_code)]
pub(super) fn clamp_list_offset(list: &ListState, offset: ListOffset) -> ListOffset {
    let count = list.item_count();
    if count == 0 {
        return ListOffset {
            item_ix: 0,
            offset_in_item: px(0.),
        };
    }
    ListOffset {
        item_ix: offset.item_ix.min(count - 1),
        offset_in_item: offset.offset_in_item.max(px(0.)),
    }
}
