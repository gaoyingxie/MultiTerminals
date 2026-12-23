//! Groups sidebar: standalone collapsible rail + compact section embedded in Bots sidebar.

use std::collections::HashSet;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::{div, px, AnyElement, App, ClickEvent, Context, FontWeight, SharedString, Window};
use mt_gpui_theme::gpui_compat::tooltip_builder;
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{h_stack, v_stack, Button, CountBadge, EllipsisLine, EmptyState, IconButton, StatusDot};
use mt_plugin_bots::types::BotRecord;
use mt_plugin_groups::groups::BotGroup;

use crate::avatar::group_faces;
use crate::state::{sidebar_rows_for, SidebarGroupRow};

use super::{dot_color, group_avatar_stack, svg, GroupsView, ICON_PLUS, ICON_USERS};

type SelectGroupHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;
type CreateGroupHandler = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct GroupsSidebarRenderOpts<'a> {
    pub bots: &'a [BotRecord],
    pub groups: &'a [BotGroup],
    pub active_group_id: Option<&'a str>,
    pub active_running_group_ids: &'a HashSet<String>,
    pub collapsed: bool,
}

pub fn render_groups_sidebar_section(
    theme: GraphiteTheme,
    opts: GroupsSidebarRenderOpts<'_>,
    on_select_group: impl Fn(&str, &mut Window, &mut App) + 'static,
    on_create_group: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let rows = sidebar_rows_for(opts.groups, opts.bots, opts.active_group_id, opts.active_running_group_ids);
    render_groups_sidebar_inner(theme, rows, opts.bots, opts.groups, opts.collapsed, Rc::new(on_select_group), Rc::new(on_create_group))
}

pub(super) fn render_groups_sidebar_inner(
    theme: GraphiteTheme,
    rows: Vec<SidebarGroupRow>,
    bots: &[BotRecord],
    groups: &[BotGroup],
    collapsed: bool,
    on_select: SelectGroupHandler,
    on_create: CreateGroupHandler,
) -> AnyElement {
    if collapsed {
        return div().id("groups-sidebar-section-collapsed").flex_none().into_any_element();
    }

    let mut title_wrap = h_stack(6.).child(
        div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg_faint.to_hsla()).child("GROUPS"),
    );
    if !rows.is_empty() {
        title_wrap = title_wrap.child(CountBadge::new(theme, rows.len()));
    }

    let head = h_stack(4.)
        .justify_between().h(px(28.)).pl(px(10.)).pr(px(8.))
        .child(title_wrap)
        .child(
            Button::new(theme, "groups-sidebar-new-group", "New Group")
                .ghost().xs()
                .icon(svg(ICON_PLUS, 11., theme.fg_dim.to_hsla()))
                .tooltip("Create a multi-bot group chat")
                .on_click(move |_, window, cx| on_create(window, cx)),
        );

    let mut list = v_stack(2.).id("groups-sidebar-list").px(px(6.)).pb(px(6.));
    if rows.is_empty() {
        list = list.child(
            EmptyState::new(theme, "No groups yet", "Create a group to chat with several bots at once.")
                .icon(svg(ICON_USERS, 18., theme.fg_faint.to_hsla())),
        );
    }

    for row in rows {
        let gid = row.group_id.clone();
        let faces = groups.iter().find(|g| g.id == row.group_id).map(|g| group_faces(g, bots)).unwrap_or_default();
        let avatar = group_avatar_stack(&theme, &faces, bots, 24.0, &row.name);
        let on_select = on_select.clone();
        let active = row.is_active;
        let dot = dot_color(&theme, row.dot_state).to_hsla();
        list = list.child(
            h_stack(8.)
                .id(SharedString::from(format!("group-row-{}", row.group_id)))
                .w_full().px(px(8.)).py(px(6.)).rounded(px(theme.metrics.radius)).border_1()
                .border_color(if active { theme.rule_strong.to_hsla() } else { gpui::transparent_black() })
                .bg(if active { theme.row_active.to_hsla() } else { gpui::transparent_black() })
                .cursor_pointer()
                .when(!active, |d| d.hover(|s| s.bg(theme.row_hover.to_hsla())))
                .tooltip(tooltip_builder(row.row_title()))
                .on_click(move |_, window, cx| on_select(&gid, window, cx))
                .child(avatar)
                .child(
                    v_stack(1.).flex_1().min_w_0()
                        .child(
                            EllipsisLine::new(
                                row.name.clone(),
                                theme.type_scale.base_sm,
                                if active { theme.fg } else { theme.fg_dim }.to_hsla(),
                            )
                            .weight(FontWeight::MEDIUM),
                        )
                        .child(EllipsisLine::new(row.subtitle(), 10.5, theme.fg_faint.to_hsla())),
                )
                .child(
                    h_stack(5.).flex_none()
                        .child(
                            div().id(SharedString::from(format!("group-count-{}", row.group_id)))
                                .tooltip(tooltip_builder(row.member_label()))
                                .child(CountBadge::new(theme, row.member_count)),
                        )
                        .child(
                            div().id(SharedString::from(format!("group-dot-{}", row.group_id)))
                                .tooltip(tooltip_builder(row.dot_title()))
                                .child(StatusDot::new(dot).size(8.0)),
                        ),
                ),
        );
    }

    v_stack(0.)
        .id("groups-sidebar-section").flex_none().w_full()
        .border_t_1().border_color(theme.rule.to_hsla())
        .child(head).child(list)
        .into_any_element()
}

impl GroupsView {
    pub(super) fn render_sidebar_section_inner(
        &mut self,
        collapsed: bool,
        active_surface: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let weak_select = cx.entity().downgrade();
        let on_select: SelectGroupHandler = Rc::new(move |gid, window, cx| {
            if let Some(view) = weak_select.upgrade() {
                view.update(cx, |v, cx| v.select_group_and_load(gid, window, cx));
            }
        });
        let weak_create = cx.entity().downgrade();
        let on_create: CreateGroupHandler = Rc::new(move |window, cx| {
            if let Some(view) = weak_create.upgrade() {
                view.update(cx, |v, cx| v.open_new_group(window, cx));
            }
        });
        let mut rows = self.state.sidebar_rows();
        if !active_surface {
            for row in &mut rows { row.is_active = false; }
        }
        render_groups_sidebar_inner(self.theme, rows, &self.state.bots, &self.state.groups, collapsed, on_select, on_create)
    }

    pub(super) fn render_sidebar(&mut self, window_width: f32, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        if self.standalone_sidebar_collapsed {
            let mut icons = v_stack(6.).id("groups-sidebar-rail-list").flex_1().min_h_0().overflow_y_scroll().items_center().py(px(4.));
            for group in self.state.groups.clone() {
                let selected = self.state.selected_group_id.as_deref() == Some(group.id.as_str());
                let faces = group_faces(&group, &self.state.bots);
                let avatar = group_avatar_stack(&theme, &faces, &self.state.bots, 28.0, &group.name);
                let gid = group.id.clone();
                icons = icons.child(
                    div()
                        .id(SharedString::from(format!("group-rail-{}", group.id)))
                        .p(px(2.)).rounded(px(6.)).border_1().cursor_pointer()
                        .border_color(if selected { theme.accent.to_hsla() } else { gpui::transparent_black() })
                        .bg(if selected { theme.row_active.to_hsla() } else { gpui::transparent_black() })
                        .tooltip(tooltip_builder(group.name.clone()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.select_group_and_load(&gid, window, cx)))
                        .child(avatar),
                );
            }
            return v_stack(6.)
                .id("groups-sidebar-rail").flex_none().w(px(44.)).h_full().items_center().py(px(8.))
                .bg(theme.surface.to_hsla()).border_r_1().border_color(theme.rule.to_hsla())
                .child(
                    IconButton::new(theme, "groups-sidebar-expand", svg("icons/panel-left-open.svg", 13., theme.fg_dim.to_hsla()))
                        .size(24.0).tooltip("Expand groups sidebar")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.standalone_sidebar_collapsed = false; cx.notify(); })),
                )
                .child(
                    IconButton::new(theme, "groups-sidebar-new-rail", svg(ICON_PLUS, 13., theme.fg_dim.to_hsla()))
                        .size(24.0).tooltip("New Group")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_new_group(window, cx))),
                )
                .child(icons)
                .into_any_element();
        }

        let sidebar_width = if window_width.is_finite() && window_width > 0.0 && window_width < 1120.0 { 224.0 } else { 248.0 };
        let section = self.render_sidebar_section_inner(false, true, cx);
        let mode_color = if self.state.backend_mode.dispatch_available() { theme.fg_faint } else { theme.warn };
        v_stack(0.)
            .id("groups-sidebar").flex_none().w(px(sidebar_width)).h_full()
            .bg(theme.surface.to_hsla()).border_r_1().border_color(theme.rule.to_hsla())
            .child(div().id("groups-sidebar-scroll").flex_1().min_h_0().overflow_y_scroll().pt(px(4.)).child(section))
            .child(
                h_stack(6.)
                    .justify_between().px(px(10.)).py(px(6.)).border_t_1().border_color(theme.rule.to_hsla())
                    .child(EllipsisLine::new(self.state.backend_mode.label(), theme.type_scale.micro, mode_color.to_hsla()))
                    .child(
                        IconButton::new(theme, "groups-sidebar-collapse", svg("icons/panel-left-close.svg", 13., theme.fg_dim.to_hsla()))
                            .size(22.0).tooltip("Collapse groups sidebar")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.standalone_sidebar_collapsed = true; cx.notify(); })),
                    ),
            )
            .into_any_element()
    }
}
