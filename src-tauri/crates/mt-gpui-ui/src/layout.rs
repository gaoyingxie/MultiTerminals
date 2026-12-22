//! Workspace layout primitives: fixed page headers, scrollable centred page
//! bodies, responsive split workspaces, sidebar navigation and empty states.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{
    div, px, AnyElement, App, ClickEvent, ElementId, FontWeight, IntoElement, RenderOnce,
    SharedString, Window,
};
use mt_gpui_theme::gpui_compat::Icon;
use mt_gpui_theme::GraphiteTheme;

use crate::badge::CountBadge;
use crate::button::ClickHandler;
use crate::card::{h_stack, v_stack, EllipsisLine, CARD_RADIUS};

/// Readable line-length cap for scrolling settings / workspace pages.
pub const PAGE_MAX_WIDTH: f32 = 920.0;

/// Fixed page header: title + optional count/subtitle on left, actions on right.
#[derive(IntoElement)]
pub struct PageHeader {
    theme: GraphiteTheme,
    title: SharedString,
    count: Option<usize>,
    subtitle: Option<SharedString>,
    actions: Vec<AnyElement>,
}

impl PageHeader {
    pub fn new(theme: GraphiteTheme, title: impl Into<SharedString>) -> Self {
        Self { theme, title: title.into(), count: None, subtitle: None, actions: Vec::new() }
    }

    pub fn count(mut self, count: usize) -> Self { self.count = Some(count); self }
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }
    pub fn actions(mut self, actions: impl IntoIterator<Item = AnyElement>) -> Self {
        self.actions.extend(actions);
        self
    }
}

impl RenderOnce for PageHeader {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut title_row = h_stack(8.).child(
            div()
                .text_size(px(self.theme.type_scale.dialog_title))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(self.theme.fg.to_hsla())
                .child(self.title),
        );
        if let Some(count) = self.count {
            title_row = title_row.child(CountBadge::new(self.theme, count));
        }
        let mut left = v_stack(2.).min_w_0().child(title_row);
        if let Some(sub) = self.subtitle {
            left = left.child(
                div()
                    .text_size(px(self.theme.type_scale.small))
                    .text_color(self.theme.fg_faint.to_hsla())
                    .child(sub),
            );
        }
        div()
            .flex_none().flex().flex_row().items_center().justify_between()
            .gap(px(16.)).px(px(20.)).py(px(12.))
            .border_b_1().border_color(self.theme.rule.to_hsla())
            .child(left)
            .child(h_stack(6.).flex_none().children(self.actions))
    }
}

/// Scrollable centred page body capped at `max_width` (defaults to [`PAGE_MAX_WIDTH`]).
#[derive(IntoElement)]
pub struct PageBody {
    id: ElementId,
    max_width: f32,
    padding: f32,
    gap: f32,
    children: Vec<AnyElement>,
}

impl PageBody {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self { id: id.into(), max_width: PAGE_MAX_WIDTH, padding: 20.0, gap: 18.0, children: Vec::new() }
    }

    pub fn max_width(mut self, width_px: f32) -> Self { self.max_width = width_px.max(320.0); self }
    pub fn padding(mut self, padding_px: f32) -> Self { self.padding = padding_px.max(0.0); self }
    pub fn gap(mut self, gap_px: f32) -> Self { self.gap = gap_px.max(0.0); self }
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
    pub fn children(mut self, items: impl IntoIterator<Item = AnyElement>) -> Self {
        self.children.extend(items);
        self
    }
}

impl RenderOnce for PageBody {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .id(self.id)
            .flex_1().min_h_0().min_w_0().overflow_y_scroll()
            .flex().flex_col().items_center().p(px(self.padding))
            .child(v_stack(self.gap).w_full().max_w(px(self.max_width)).children(self.children))
    }
}

/// Configuration for responsive 3-column [`SplitWorkspace`] sizing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitLayoutSpec {
    pub sidebar_width: f32,
    pub sidebar_narrow_width: f32,
    pub sidebar_collapsed_width: f32,
    pub inspector_overlay_breakpoint: f32,
    pub sidebar_narrow_breakpoint: f32,
    pub inspector_min_width: f32,
    pub inspector_max_width: f32,
}

impl Default for SplitLayoutSpec {
    fn default() -> Self {
        Self {
            sidebar_width: 232.0,
            sidebar_narrow_width: 212.0,
            sidebar_collapsed_width: 44.0,
            inspector_overlay_breakpoint: 1180.0,
            sidebar_narrow_breakpoint: 1100.0,
            inspector_min_width: 320.0,
            inspector_max_width: 336.0,
        }
    }
}

/// Computed responsive widths and overlay state for a [`SplitWorkspace`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitLayoutMetrics {
    pub sidebar_width: f32,
    pub sidebar_collapsed: bool,
    pub inspector_width: f32,
    pub inspector_overlay: bool,
    pub show_inspector: bool,
}

/// Compute responsive sidebar/inspector column widths so the centre pane never
/// gets crushed on 1024px–1296px windows.
pub fn compute_split_layout(
    window_width: f32,
    spec: SplitLayoutSpec,
    sidebar_collapsed: bool,
    inspector_open: bool,
    narrow_inspector_open: bool,
) -> SplitLayoutMetrics {
    let w = if window_width.is_finite() && window_width > 0.0 { window_width } else { 1296.0 };
    let narrow = w < spec.inspector_overlay_breakpoint;
    let sidebar_width = if sidebar_collapsed {
        spec.sidebar_collapsed_width
    } else if w < spec.sidebar_narrow_breakpoint {
        spec.sidebar_narrow_width
    } else {
        spec.sidebar_width
    };
    let inspector_width = if narrow {
        (w - 300.0).clamp(290.0, 322.0)
    } else {
        (w * 0.25).clamp(spec.inspector_min_width, spec.inspector_max_width).round()
    };
    SplitLayoutMetrics {
        sidebar_width,
        sidebar_collapsed,
        inspector_width,
        inspector_overlay: narrow,
        show_inspector: if narrow { narrow_inspector_open } else { inspector_open },
    }
}

/// Two- or three-pane workspace shell: optional left sidebar, flexible centre,
/// and optional right inspector (docked or overlay).
#[derive(IntoElement)]
pub struct SplitWorkspace {
    theme: GraphiteTheme,
    sidebar: Option<(f32, AnyElement)>,
    center: AnyElement,
    inspector: Option<(f32, bool, AnyElement)>,
}

impl SplitWorkspace {
    pub fn new(theme: GraphiteTheme, center: impl IntoElement) -> Self {
        Self { theme, sidebar: None, center: center.into_any_element(), inspector: None }
    }

    pub fn sidebar(mut self, width_px: f32, content: impl IntoElement) -> Self {
        self.sidebar = Some((width_px.max(36.0), content.into_any_element()));
        self
    }

    pub fn inspector(mut self, width_px: f32, overlay: bool, content: impl IntoElement) -> Self {
        self.inspector = Some((width_px.max(200.0), overlay, content.into_any_element()));
        self
    }
}

impl RenderOnce for SplitWorkspace {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut root = div()
            .relative().size_full().flex().flex_row().min_w_0().min_h_0()
            .bg(self.theme.canvas.to_hsla());
        if let Some((width, sidebar)) = self.sidebar {
            root = root.child(
                div()
                    .flex_none().w(px(width)).h_full().flex().flex_col().min_h_0()
                    .bg(self.theme.surface.to_hsla())
                    .border_r_1().border_color(self.theme.rule.to_hsla())
                    .child(sidebar),
            );
        }
        root = root.child(
            div().flex_1().min_w_0().min_h_0().h_full().flex().flex_col().child(self.center),
        );
        if let Some((width, overlay, inspector)) = self.inspector {
            let panel = div()
                .w(px(width)).h_full().flex().flex_col().min_h_0()
                .bg(self.theme.surface.to_hsla())
                .border_l_1().border_color(self.theme.rule_strong.to_hsla())
                .child(inspector);
            root = if overlay {
                root.child(
                    panel.absolute().top(px(0.)).right(px(0.))
                        .shadow(self.theme.shadow.to_box_shadows()).occlude(),
                )
            } else {
                root.child(panel.flex_none())
            };
        }
        root
    }
}

/// Selectable row inside [`SidebarNav`].
#[derive(IntoElement)]
pub struct SidebarNavItem {
    theme: GraphiteTheme,
    id: ElementId,
    label: SharedString,
    icon: Option<Icon>,
    count: Option<usize>,
    active: bool,
    on_click: Option<ClickHandler>,
}

impl SidebarNavItem {
    pub fn new(theme: GraphiteTheme, id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self { theme, id: id.into(), label: label.into(), icon: None, count: None, active: false, on_click: None }
    }

    pub fn icon(mut self, icon: Icon) -> Self { self.icon = Some(icon); self }
    pub fn count(mut self, count: usize) -> Self { self.count = Some(count); self }
    pub fn active(mut self, active: bool) -> Self { self.active = active; self }
    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for SidebarNavItem {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let active = self.active;
        let bg = if active { self.theme.tab_active.to_hsla() } else { gpui::transparent_black() };
        let border = if active { self.theme.tab_active_ring.to_hsla() } else { gpui::transparent_black() };
        let fg = if active { self.theme.fg } else { self.theme.fg_dim }.to_hsla();
        let icon_color = if active { self.theme.accent } else { self.theme.fg_faint }.to_hsla();
        let (hover_bg, hover_fg) = (self.theme.row_hover.to_hsla(), self.theme.fg.to_hsla());

        let mut left = h_stack(7.).flex_1().min_w_0();
        if let Some(icon) = self.icon {
            left = left.child(icon.text_color(icon_color));
        }
        left = left.child(EllipsisLine::new(self.label, self.theme.type_scale.base_sm, fg));

        let mut row = div()
            .id(self.id)
            .flex_none().flex().flex_row().items_center().justify_between()
            .gap(px(6.)).h(px(28.)).px(px(8.))
            .rounded(px(self.theme.metrics.radius_lg))
            .border_1().border_color(border).bg(bg)
            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .cursor_pointer()
            .when(!active, |el| el.hover(move |s| s.bg(hover_bg).text_color(hover_fg)))
            .child(left);
        if let Some(count) = self.count {
            row = row.child(CountBadge::new(self.theme, count));
        }
        if let Some(handler) = self.on_click {
            row = row.on_click(move |event, window, cx| handler(event, window, cx));
        }
        row
    }
}

/// Vertical sidebar navigation group with optional quiet section label.
#[derive(IntoElement)]
pub struct SidebarNav {
    theme: GraphiteTheme,
    heading: Option<SharedString>,
    items: Vec<AnyElement>,
}

impl SidebarNav {
    pub fn new(theme: GraphiteTheme) -> Self { Self { theme, heading: None, items: Vec::new() } }
    pub fn heading(mut self, title: impl Into<SharedString>) -> Self { self.heading = Some(title.into()); self }
    pub fn item(mut self, item: impl IntoElement) -> Self { self.items.push(item.into_any_element()); self }
    pub fn items(mut self, items: impl IntoIterator<Item = AnyElement>) -> Self { self.items.extend(items); self }
}

impl RenderOnce for SidebarNav {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut col = v_stack(2.).w_full().px(px(6.)).py(px(4.));
        if let Some(heading) = self.heading {
            col = col.child(
                div()
                    .px(px(8.)).pt(px(4.)).pb(px(3.))
                    .text_size(px(self.theme.type_scale.micro))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(self.theme.fg_faint.to_hsla())
                    .child(heading),
            );
        }
        col.children(self.items)
    }
}

/// Dashed Graphite empty state with optional icon, title, description and CTA.
#[derive(IntoElement)]
pub struct EmptyState {
    theme: GraphiteTheme,
    icon: Option<Icon>,
    title: SharedString,
    description: SharedString,
    action: Option<AnyElement>,
}

impl EmptyState {
    pub fn new(
        theme: GraphiteTheme,
        title: impl Into<SharedString>,
        description: impl Into<SharedString>,
    ) -> Self {
        Self { theme, icon: None, title: title.into(), description: description.into(), action: None }
    }

    pub fn icon(mut self, icon: Icon) -> Self { self.icon = Some(icon); self }
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut el = div()
            .flex().flex_col().items_center().justify_center()
            .gap(px(7.)).py(px(22.)).px(px(16.))
            .rounded(px(CARD_RADIUS))
            .border_1().border_dashed().border_color(self.theme.rule_strong.to_hsla())
            .bg(self.theme.row_hover.to_hsla())
            .text_align(gpui::TextAlign::Center);
        if let Some(icon) = self.icon {
            el = el.child(icon.text_color(self.theme.fg_faint.to_hsla()));
        }
        el = el
            .child(
                div()
                    .text_size(px(self.theme.type_scale.base_md))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(self.theme.fg_dim.to_hsla())
                    .child(self.title),
            )
            .child(
                div()
                    .text_size(px(self.theme.type_scale.small))
                    .text_color(self.theme.fg_faint.to_hsla())
                    .child(self.description),
            );
        if let Some(action) = self.action {
            el = el.child(div().pt(px(4.)).child(action));
        }
        el
    }
}

