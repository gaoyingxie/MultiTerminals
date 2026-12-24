//! Title bar, main pane, terminal split layout, tab bar, and pane drag-drop.

use gpui::{
    canvas, div, px, AnyElement, ClickEvent, Context, FontWeight, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, SharedString, Window,
};
use gpui_component::{Icon, Sizable};
use gpui_kit::assets::IconName;
use mt_core::types::DefaultSurface;
use mt_gpui_theme::gpui_compat::{svg_icon, title_bar_chrome, tooltip_builder};
use mt_gpui_theme::{
    tab_chip, tab_chip_action_button, tab_chip_close_button, tab_chip_icon, tab_chip_label,
    tab_chip_status_dot, tab_chip_tag, GraphiteTheme, MONO_FONT_FAMILY,
};
use mt_gpui_shell::shortcuts::{hint_for, ShellAction};
use mt_gpui_ui::{h_stack, v_stack, Button, Card, Hairline, KbdPill, StatusDot, Tone};
use mt_workspace_model::layout::{self as pane_layout, PaneDir, PaneLayout, PaneSide, SplitSide};
use mt_workspace_model::reorder::{tab_insertion_for, TabChip};

use crate::menu_ui;
use crate::orchestration_ui::{OrchestrationSession, WorkerOverlayMode};
use crate::project_layouts;
use crate::settings::{SIDEBAR_WIDTH_MAX, SIDEBAR_WIDTH_MIN};
use crate::terminal::TerminalStatus;
use crate::terminal_agent;
use crate::workspace::sidebar_groups;

use super::dialogs::SETTINGS_PANEL_W;
use super::plugin_surface::PluginSurface;
use super::*;

pub(super) use super::session_registry::session_has_chat_face;

pub(super) fn truncate_label(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum EmptyAction {
    NewTerminal,
    Agent { command: String, label: String },
}

pub(super) fn empty_project_actions(agents: &[AgentEntry]) -> Vec<EmptyAction> {
    let mut actions = vec![EmptyAction::NewTerminal];
    actions.extend(agents.iter().map(|a| EmptyAction::Agent {
        command: a.command.clone(),
        label: a.label.clone(),
    }));
    actions
}

pub(super) fn empty_project_description(has_agents: bool) -> &'static str {
    if has_agents {
        "No terminals yet. Start a shell, or pick an agent below."
    } else {
        "No terminals yet. Start a shell to get going."
    }
}

pub(super) fn empty_row_subtitle<'a>(title: &str, subtitle: &'a str) -> Option<&'a str> {
    (!subtitle.is_empty() && !subtitle.eq_ignore_ascii_case(title)).then_some(subtitle)
}

fn empty_state_badge(theme: &GraphiteTheme, icon_name: IconName) -> gpui::Div {
    div()
        .flex_none().size(px(40.)).flex().items_center().justify_center()
        .rounded(px(theme.metrics.radius_lg)).border_1().border_color(theme.rule.to_hsla())
        .bg(theme.row_hover.to_hsla())
        .child(Icon::new(icon_name).with_size(px(18.)).text_color(theme.fg_dim.to_hsla()))
}

fn empty_state_title(theme: &GraphiteTheme, title: impl Into<SharedString>) -> gpui::Div {
    div()
        .max_w_full().text_size(px(theme.type_scale.dialog_title))
        .font_weight(FontWeight::MEDIUM).text_color(theme.fg.to_hsla())
        .overflow_hidden().text_ellipsis().child(title.into())
}

fn empty_state_description(theme: &GraphiteTheme, text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(theme.type_scale.base_md)).line_height(gpui::relative(1.5))
        .text_color(theme.fg_faint.to_hsla()).text_align(gpui::TextAlign::Center)
        .child(text.into())
}

const APP_MARK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"><path d="M8.6 6.4V5.2a1.6 1.6 0 0 1 1.6-1.6h8a1.6 1.6 0 0 1 1.6 1.6v8a1.6 1.6 0 0 1-1.6 1.6h-1.2"/><rect x="3.4" y="8.4" width="13.2" height="10.4" rx="2"/><path d="M6.6 12.2 8.7 13.9 6.6 15.6"/><path d="M10.4 15.6h3.4"/></svg>"#;

impl AppView {
    pub(super) fn cancel_drag(&mut self) {
        let persist = matches!(
            self.drag,
            Some(DragState::Divider { .. }) | Some(DragState::SidebarResize { .. })
        );
        self.drag = None;
        self.drop_hint = None;
        self.pending_project_drop = None;
        self.pending_workspace_drop = None;
        if persist {
            self.persist_state();
        }
    }

    fn pane_area_rect(&self, window: &Window) -> UiRect {
        if let Some(rect) = *self.pane_area.borrow() {
            if rect.w > 1.0 && rect.h > 1.0 {
                return rect;
            }
        }
        let viewport = window.viewport_size();
        let x = if self.settings.sidebar_visible { self.settings.sidebar_width as f32 } else { 0.0 };
        let right = if self.settings_open { SETTINGS_PANEL_W } else { 0.0 };
        let y = 34.0 + self.settings.theme.graphite().metrics.bar_h;
        UiRect {
            x,
            y,
            w: (viewport.width.as_f32() - x - right).max(1.0),
            h: (viewport.height.as_f32() - y).max(1.0),
        }
    }

    pub(super) fn model_box_contains(b: &pane_layout::Box, x: f64, y: f64) -> bool {
        x >= b.x && x <= b.x + b.w && y >= b.y && y <= b.y + b.h
    }

    fn pane_side_for(rect: &pane_layout::Box, x: f64, y: f64) -> PaneSide {
        let edge_x = (rect.w * 0.3).min(140.0);
        let edge_y = (rect.h * 0.3).min(140.0);
        let mut best: Option<(PaneSide, f64)> = None;
        let mut consider = |side: PaneSide, distance: f64, limit: f64| {
            if distance <= limit && best.is_none_or(|(_, d)| distance < d) {
                best = Some((side, distance));
            }
        };
        if rect.w >= pane_layout::MIN_PANE * 2.0 {
            consider(PaneSide::Left, x - rect.x, edge_x);
            consider(PaneSide::Right, rect.x + rect.w - x, edge_x);
        }
        if rect.h >= pane_layout::MIN_PANE * 2.0 {
            consider(PaneSide::Top, y - rect.y, edge_y);
            consider(PaneSide::Bottom, rect.y + rect.h - y, edge_y);
        }
        best.map_or(PaneSide::Center, |(side, _)| side)
    }

    fn pane_tab_chips(&self, tabs: &[String]) -> Vec<TabChip> {
        let rects = self.chip_rects.borrow();
        tabs.iter()
            .filter_map(|id| {
                rects.get(id).map(|r| TabChip {
                    id: id.clone(),
                    left: f64::from(r.x),
                    right: f64::from(r.x + r.w),
                })
            })
            .collect()
    }

    fn compute_drop_hint(&self, session_id: &str, x: f32, y: f32, window: &Window) -> Option<DropHint> {
        let layout = self.layout.as_ref()?;
        let area = self.pane_area_rect(window);
        let (xf, yf) = (f64::from(x), f64::from(y));
        let panes = pane_layout::panes(Some(layout), area.to_model());
        for pb in panes.iter().rev() {
            if Self::model_box_contains(&pb.head, xf, yf) {
                if pb.tabs.iter().any(|id| id == session_id) {
                    let chips = self.pane_tab_chips(&pb.tabs);
                    return tab_insertion_for(&chips, session_id, xf).map(|ins| DropHint {
                        x: ins.x as f32 - 1.0,
                        y: pb.head.y as f32,
                        w: 2.0,
                        h: pb.head.h as f32,
                        label: String::new(),
                    });
                }
                return Some(DropHint {
                    x: pb.head.x as f32,
                    y: pb.head.y as f32,
                    w: pb.head.w as f32,
                    h: pb.head.h as f32,
                    label: "Move here".to_string(),
                });
            }
            if Self::model_box_contains(&pb.r#box, xf, yf) {
                let side = Self::pane_side_for(&pb.r#box, xf, yf);
                let same_pane = pb.tabs.iter().any(|id| id == session_id);
                if (side == PaneSide::Center && same_pane) || (side != PaneSide::Center && same_pane && pb.tabs.len() == 1) {
                    return None;
                }
                let (x0, y0, w0, h0) = (pb.r#box.x, pb.r#box.y, pb.r#box.w, pb.r#box.h);
                let (hx, hy, hw, hh, label) = match side {
                    PaneSide::Center => (x0, y0, w0, h0, "Move here"),
                    PaneSide::Left => (x0, y0, w0 / 2.0, h0, "Split left"),
                    PaneSide::Right => (x0 + w0 / 2.0, y0, w0 / 2.0, h0, "Split right"),
                    PaneSide::Top => (x0, y0, w0, h0 / 2.0, "Split up"),
                    PaneSide::Bottom => (x0, y0 + h0 / 2.0, w0, h0 / 2.0, "Split down"),
                };
                return Some(DropHint {
                    x: hx as f32,
                    y: hy as f32,
                    w: hw as f32,
                    h: hh as f32,
                    label: label.to_string(),
                });
            }
        }
        None
    }

    pub(super) fn apply_tab_layout(&mut self, next: PaneLayout, session_id: &str, cx: &mut Context<Self>) {
        let is_chat = self
            .workspace
            .state
            .sessions
            .iter()
            .any(|s| s.id == session_id && super::session_registry::is_chat_surface(s));
        self.layout = Some(next);
        if let Some(tree) = project_layouts::focus_session(&mut self.workspace.state, self.layout.as_ref(), session_id, None) {
            self.layout = Some(tree);
        }
        self.active_session = Some(session_id.to_string());
        self.selected_project = self.workspace.state.active_project_id.clone();
        self.groups = sidebar_groups(&self.workspace.state);
        if is_chat {
            self.chat.update(cx, |chat, cx| {
                let _ = chat.focus_session(session_id, cx);
            });
        } else {
            self.ensure_session_started(session_id, cx);
            self.pending_terminal_focus = true;
        }
        self.persist_state();
        cx.notify();
    }

    fn perform_tab_drop(&mut self, session_id: &str, x: f32, y: f32, window: &Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout.clone() else { return };
        let area = self.pane_area_rect(window);
        let (xf, yf) = (f64::from(x), f64::from(y));
        let panes = pane_layout::panes(Some(&layout), area.to_model());
        let in_layout = pane_layout::contains_session(Some(&layout), session_id);
        let move_or_add = |target: &str| {
            if in_layout {
                pane_layout::move_tab(Some(&layout), session_id, target)
            } else {
                pane_layout::add_tab(Some(&layout), Some(target), session_id)
            }
        };
        let mut next: Option<PaneLayout> = None;
        for pb in panes.iter().rev() {
            if Self::model_box_contains(&pb.head, xf, yf) {
                if pb.tabs.iter().any(|id| id == session_id) {
                    let chips = self.pane_tab_chips(&pb.tabs);
                    if let Some(ins) = tab_insertion_for(&chips, session_id, xf) {
                        next = project_layouts::drop_tab_in_pane(Some(&layout), session_id, &pb.active, PaneSide::Center, Some(ins.index));
                    }
                } else {
                    next = move_or_add(&pb.active);
                }
                break;
            }
            if Self::model_box_contains(&pb.r#box, xf, yf) {
                let side = Self::pane_side_for(&pb.r#box, xf, yf);
                let same_pane = pb.tabs.iter().any(|id| id == session_id);
                if side != PaneSide::Center && same_pane && pb.tabs.len() == 1 {
                    break;
                }
                if side == PaneSide::Center {
                    if !same_pane {
                        next = move_or_add(&pb.active);
                    }
                } else if let Some(split_side) = side.split_side() {
                    next = pane_layout::split_with_tab(Some(&layout), &pb.active, split_side, session_id);
                }
                break;
            }
        }
        if let Some(next) = next {
            if Some(&next) != self.layout.as_ref() {
                self.apply_tab_layout(next, session_id, cx);
            }
        }
        self.drop_hint = None;
        cx.notify();
    }

    pub(super) fn handle_root_mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let (x, y) = (event.position.x.as_f32(), event.position.y.as_f32());
        self.last_pointer = (x, y);
        let Some(drag) = self.drag.clone() else { return };
        match drag {
            DragState::Tab { session_id, start_x, start_y, active } => {
                if !active {
                    if (x - start_x).abs() < 4.0 && (y - start_y).abs() < 4.0 {
                        return;
                    }
                    self.drag = Some(DragState::Tab { session_id: session_id.clone(), start_x, start_y, active: true });
                }
                self.drop_hint = self.compute_drop_hint(&session_id, x, y, window);
                cx.notify();
            }
            DragState::Divider { path, area, dir } => {
                let (ratio, along) = match dir {
                    PaneDir::Row => ((f64::from(x) - area.x) / area.w.max(1.0), area.w),
                    PaneDir::Col => ((f64::from(y) - area.y) / area.h.max(1.0), area.h),
                };
                let floor = (pane_layout::MIN_PANE / along.max(1.0)).min(0.45);
                if let Some(next) = pane_layout::set_ratio(self.layout.as_ref(), &path, ratio.clamp(floor, 1.0 - floor)) {
                    self.layout = Some(next);
                    cx.notify();
                }
            }
            DragState::SidebarResize { start_x, start_width } => {
                let width = (start_width + (x - start_x)).clamp(SIDEBAR_WIDTH_MIN as f32, SIDEBAR_WIDTH_MAX as f32);
                self.settings.set_sidebar_width(f64::from(width));
                self.sync_plugin_host_width(cx);
                cx.notify();
            }
            DragState::ReviewerResize { start_x, start_width } => {
                let viewport_w = window.viewport_size().width.as_f32();
                self.docked_reviewer_width =
                    super::pptx_reviewer::clamp_docked_reviewer_width(start_width - (x - start_x), viewport_w);
                cx.notify();
            }
            DragState::Slider { id, rect } => {
                if let Some(spec) = menu_ui::slider_spec(&id) {
                    let t = if rect.w <= 0.0 { 0.0 } else { (x - rect.x) / rect.w };
                    let value = spec.value_at(t);
                    self.preview_settings(|s| menu_ui::apply_slider_value(s, &id, value), cx);
                }
            }
        }
    }

    pub(super) fn handle_root_mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        match drag {
            DragState::Tab { session_id, active, .. } => {
                if active {
                    self.perform_tab_drop(&session_id, event.position.x.as_f32(), event.position.y.as_f32(), window, cx);
                }
                self.drop_hint = None;
            }
            DragState::Divider { .. } => self.persist_state(),
            DragState::SidebarResize { .. } | DragState::Slider { .. } => self.commit_settings(cx),
            DragState::ReviewerResize { .. } => {}
        }
        cx.notify();
    }

    pub(super) fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.settings.theme.graphite();
        let sidebar_visible = self.settings.sidebar_visible;
        let rule = theme.rule.to_hsla();
        let fg_dim = theme.fg_dim.to_hsla();
        let stop_drag = |el: gpui::Div| {
            el.flex_none().occlude().on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
        };

        let mut corner_rail = h_stack(6.).justify_between().flex_none().h_full().pr(px(8.));
        if sidebar_visible {
            let rail_w = (self.settings.sidebar_width as f32 - 12.0).max(160.0);
            corner_rail = corner_rail.w(px(rail_w)).border_r_1().border_color(rule);
        }
        corner_rail = corner_rail
            .child(
                h_stack(6.).min_w_0()
                    .child(Icon::default().data(APP_MARK_SVG).with_size(px(16.)).text_color(fg_dim))
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(12.)).text_color(fg_dim).truncate().child("MultiTerminals")),
            )
            .child(stop_drag(div()).child(icon_button(
                theme,
                SharedString::from("toggle-sidebar"),
                if sidebar_visible { IconName::PanelLeftClose } else { IconName::PanelLeftOpen },
                "Toggle sidebar (Ctrl+B)",
                cx,
                |this, cx| this.toggle_sidebar(cx),
            )));

        let right_chrome = h_stack(4.)
            .flex_none()
            .when(self.settings.plugins.pptx_reviewer, |el| {
                el.child(stop_drag(div()).child(icon_button(
                    theme,
                    SharedString::from("open-pptx-reviewer"),
                    IconName::FileText,
                    "Review presentation (Ctrl+Shift+O)",
                    cx,
                    |this, cx| this.pick_presentation_to_review(cx),
                )))
            })
            .child(stop_drag(div()).child(icon_button(
                theme,
                SharedString::from("open-browser"),
                IconName::Globe,
                "Open local browser (Ctrl+Shift+B)",
                cx,
                |this, cx| this.open_browser(None, cx),
            )))
            .when(!sidebar_visible, |el| {
                el.child(stop_drag(div()).child(icon_button(
                    theme,
                    SharedString::from("menu-toggle"),
                    IconName::Settings,
                    "Settings & menu",
                    cx,
                    |this, cx| this.toggle_gear_menu(cx),
                )))
            });

        let titlebar_tabs = self.render_titlebar_tabs(theme, cx);
        title_bar_chrome(theme, theme.metrics.bar_h)
            .border_color(rule)
            .child(
                h_stack(8.)
                    .flex_1().min_w_0().h_full()
                    .child(corner_rail)
                    .when_some(titlebar_tabs, |el, tabs| el.child(tabs)),
            )
            .child(right_chrome)
    }

    pub(super) fn render_main(&self, window: &mut Window, theme: &GraphiteTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let active_session_id = if self.active_tab == MainTab::Chat {
            self.chat.read(cx).active_tab_id()
        } else {
            self.active_session.clone()
        };
        let active_orch_session = active_session_id.map(|id| {
            let conv = self.workspace.state.sessions.iter().find(|s| s.id == id).and_then(|s| s.conversation_id.clone());
            OrchestrationSession::new(id, conv.as_deref())
        });
        let active_orch_label = active_orch_session
            .as_ref()
            .and_then(|s| self.workspace.state.sessions.iter().find(|rec| rec.id == s.id).map(|rec| rec.title.clone()))
            .unwrap_or_else(|| "Session".to_string());

        let banner = active_orch_session.as_ref().and_then(|s| self.orch.update(cx, |ui, cx| ui.render_banner(s, theme, cx)));
        let summary_overlay = self.orch.update(cx, |ui, cx| {
            let summary_session = ui
                .summary_session_id()
                .map(|sid| {
                    let conv = self
                        .workspace
                        .state
                        .sessions
                        .iter()
                        .find(|s| s.id == sid)
                        .and_then(|s| s.conversation_id.clone());
                    OrchestrationSession::new(sid.to_string(), conv.as_deref())
                })
                .or_else(|| active_orch_session.clone())
                .unwrap_or_else(|| OrchestrationSession::new("", None));
            let summary_label = self
                .workspace
                .state
                .sessions
                .iter()
                .find(|rec| rec.id == summary_session.id)
                .map(|rec| rec.title.clone())
                .unwrap_or_else(|| active_orch_label.clone());
            ui.render_summary_overlay(&summary_session, &summary_label, theme, cx)
        });
        let chat_for_worker = self.chat.clone();
        let review_for_worker = self.review.clone();
        let worker_overlay = self.orch.update(cx, |ui, orch_cx| {
            let body = ui.active_worker_id().and_then(|wid| {
                if ui.worker_overlay_mode() == WorkerOverlayMode::Review
                    && ui.active_worker_has_review()
                {
                    Some(
                        div()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .flex()
                            .child(review_for_worker.clone())
                            .into_any_element(),
                    )
                } else {
                    chat_for_worker
                        .read(orch_cx)
                        .worker_chat_view(wid)
                        .map(|v| v.into_any_element())
                }
            });
            ui.render_worker_overlay(theme, body, orch_cx)
        });

        let body: AnyElement = match self.active_tab {
            MainTab::Terminal => self.render_terminal_pane(window, theme, cx).into_any_element(),
            MainTab::Chat => div().flex_1().min_h_0().min_w_0().flex().flex_col().child(self.chat.clone()).into_any_element(),
            tab => match PluginSurface::from_tab(tab) {
                Some(surface) => self.render_plugin_surface(surface, theme),
                None => div().into_any_element(),
            },
        };
        let workspace_review_overlay = self.render_workspace_review_overlay(theme, cx);
        div()
            .flex_1().min_w_0().h_full().flex().flex_col().relative()
            .bg(theme.canvas.to_hsla())
            .child(body)
            .children(banner)
            .children(summary_overlay)
            .children(worker_overlay)
            .children(workspace_review_overlay)
    }

    fn render_workspace_review_overlay(
        &self,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let overlay = self.workspace_review.as_ref()?;
        let branch = self
            .review
            .read(cx)
            .state()
            .snapshot
            .as_ref()
            .and_then(|snap| snap.branch.clone());
        let header = h_stack(8.)
            .flex_none()
            .h(px(theme.metrics.bar_h))
            .pl(px(10.))
            .pr(px(theme.metrics.caption_reserve))
            .border_b_1()
            .border_color(theme.rule.to_hsla())
            .bg(theme.surface.to_hsla())
            .child(
                Button::new(*theme, "workspace-review-back", "← Back")
                    .ghost()
                    .sm()
                    .tooltip("Back to chat (Esc)")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.close_workspace_review(cx);
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(theme.type_scale.base_lg))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.fg.to_hsla())
                    .text_ellipsis()
                    .child(format!("Review · {}", overlay.title)),
            )
            .when_some(branch, |el, branch| {
                el.child(
                    h_stack(4.)
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(theme.metrics.radius))
                        .bg(theme.row_hover.to_hsla())
                        .child(
                            Icon::new(IconName::GitBranch)
                                .with_size(px(12.))
                                .text_color(theme.fg_dim.to_hsla()),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT_FAMILY)
                                .text_size(px(theme.type_scale.micro))
                                .text_color(theme.fg_dim.to_hsla())
                                .child(branch),
                        ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(MONO_FONT_FAMILY)
                    .text_size(px(theme.type_scale.small))
                    .text_color(theme.fg_faint.to_hsla())
                    .text_ellipsis()
                    .child(overlay.cwd.clone()),
            );

        Some(
            div()
                .id("workspace-review-overlay")
                .absolute()
                .top(px(0.))
                .left(px(0.))
                .size_full()
                .occlude()
                .flex()
                .flex_col()
                .bg(theme.canvas.to_hsla())
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .flex()
                        .child(self.review.clone()),
                )
                .into_any_element(),
        )
    }
    fn render_plugin_surface(&self, surface: PluginSurface, theme: &GraphiteTheme) -> AnyElement {
        if let Some(view) = self.plugins.element(surface) {
            return div().flex_1().min_h_0().min_w_0().child(view).into_any_element();
        }
        let title = surface.label();
        let error = self.plugins.error(surface);
        let detail = error.unwrap_or("Plugin view is unavailable. Check Settings → Plugins and the app logs, then restart the app.");
        div()
            .flex_1().min_h_0().min_w_0().flex().items_center().justify_center()
            .bg(theme.canvas.to_hsla()).p(px(24.))
            .child(
                div().max_w(px(520.)).child(
                    Card::new(*theme)
                        .padding(16.0).gap(8.0)
                        .child(
                            div()
                                .text_size(px(theme.type_scale.dialog)).font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.danger.to_hsla())
                                .child(format!("{title} plugin unavailable")),
                        )
                        .child(div().text_size(px(theme.type_scale.body)).text_color(theme.fg_dim.to_hsla()).child(detail.to_string())),
                ),
            )
            .into_any_element()
    }

    fn render_terminal_pane(&self, window: &mut Window, theme: &GraphiteTheme, cx: &mut Context<Self>) -> impl IntoElement {
        self.chip_rects.borrow_mut().clear();
        let area = self.pane_area_rect(window);
        let store = self.pane_area.clone();
        let probe = canvas(
            move |bounds, _, _| *store.borrow_mut() = Some(UiRect::from_bounds(bounds)),
            |_, _, _, _| {},
        )
        .absolute().top(px(0.)).left(px(0.)).size_full();

        let mut container = div()
            .relative().flex_1().min_h_0().min_w_0().overflow_hidden()
            .bg(theme.canvas.to_hsla())
            .child(probe);

        if let Some(hint) = &self.drop_hint {
            let mut overlay = div()
                .absolute().left(px(hint.x - area.x)).top(px(hint.y - area.y))
                .w(px(hint.w.max(1.0))).h(px(hint.h.max(1.0)))
                .border_2().border_color(theme.accent.to_hsla()).rounded(px(theme.metrics.radius));
            overlay = if hint.label.is_empty() {
                overlay.bg(theme.accent.to_hsla())
            } else {
                overlay
                    .bg(theme.accent_wash.to_hsla()).flex().items_center().justify_center()
                    .text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla())
                    .child(hint.label.clone())
            };
            container = container.child(overlay);
        }

        let Some(layout) = self.layout.as_ref() else {
            return container.child(self.render_empty_project(theme, cx));
        };

        let pane_boxes = pane_layout::panes(Some(layout), area.to_model());
        for pb in &pane_boxes {
            container = container.child(
                div()
                    .absolute().left(px(pb.pane.x as f32 - area.x)).top(px(pb.pane.y as f32 - area.y))
                    .w(px(pb.pane.w as f32)).h(px(pb.pane.h as f32))
                    .child(self.render_pane_box(pb, pane_boxes.len(), theme, cx)),
            );
        }
        for divider in pane_layout::divider_rects(Some(layout), area.to_model()) {
            let path = divider.path.clone();
            let area_box = divider.area;
            let dir = divider.dir;
            let cursor = match dir {
                PaneDir::Row => gpui::CursorStyle::ResizeColumn,
                PaneDir::Col => gpui::CursorStyle::ResizeRow,
            };
            container = container.child(
                div()
                    .id(gpui::ElementId::Name(SharedString::from(format!("divider-{}", divider.path))))
                    .absolute().left(px(divider.x as f32 - area.x)).top(px(divider.y as f32 - area.y))
                    .w(px(divider.w.max(2.0) as f32)).h(px(divider.h.max(2.0) as f32))
                    .cursor(cursor)
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.drag = Some(DragState::Divider { path: path.clone(), area: area_box, dir });
                        cx.notify();
                    })),
            );
        }
        container
    }

    /// Moment #1: the terminal empty state. Real project context, one quiet
    /// hairline list of launch options, a single primary action and the real
    /// keybindings — no decorative icon box, no stray corner button.
    fn render_empty_project(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let Some(project) = self
            .selected_project
            .as_deref()
            .and_then(|id| self.workspace.state.projects.iter().find(|p| p.id == id))
            .cloned()
        else {
            return self.render_no_project(theme, cx);
        };

        let actions = empty_project_actions(self.agents.as_deref().unwrap_or_default());
        let has_agents = actions.len() > 1;
        let pid = project.id.clone();
        let menu_pid = project.id.clone();
        let meta = self.git_meta.get(&project.id);
        let cwd = crate::git_meta::cwd_for_project_path(&project.path, meta);
        let branch = crate::git_meta::branch_for(&project.path, meta);
        let dirty = meta.and_then(|m| m.dirty).unwrap_or(false);
        let shell_label = self
            .settings
            .shell
            .as_deref()
            .and_then(|path| self.shells.iter().find(|s| s.path == path))
            .map(|s| s.label.clone())
            .unwrap_or_else(|| "System default".to_string());

        let mut stack = v_stack(0.)
            .w_full().max_w(px(520.))
            .child(
                v_stack(4.)
                    .child(
                        div()
                            .text_size(px(theme.type_scale.dialog_title))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.fg.to_hsla())
                            .overflow_hidden().text_ellipsis()
                            .child(project.name.clone()),
                    )
                    .child(
                        h_stack(8.)
                            .child(
                                div()
                                    .flex_1().min_w_0()
                                    .font_family(MONO_FONT_FAMILY)
                                    .text_size(px(theme.type_scale.small))
                                    .text_color(theme.fg_faint.to_hsla())
                                    .overflow_hidden().text_ellipsis()
                                    .child(cwd),
                            )
                            .when_some(branch, |el, branch| {
                                el.child(
                                    h_stack(4.).flex_none()
                                        .child(Icon::new(IconName::GitBranch).with_size(px(12.)).text_color(theme.fg_faint.to_hsla()))
                                        .child(div().text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla()).child(branch)),
                                )
                            })
                            .when(dirty, |el| el.child(StatusDot::tone(theme, Tone::Warn).size(5.0))),
                    ),
            )
            .child(div().mt(px(16.)).child(Hairline::new(*theme)))
            .child(
                div()
                    .mt(px(16.))
                    .text_size(px(theme.type_scale.base_md))
                    .text_color(theme.fg_faint.to_hsla())
                    .child(empty_project_description(has_agents)),
            );

        let mut list = v_stack(0.).w_full().mt(px(8.));
        for action in actions {
            match action {
                EmptyAction::NewTerminal => {
                    let new_pid = pid.clone();
                    list = list.child(
                        h_stack(8.)
                            .id("empty-shell")
                            .h(px(28.)).px(px(8.)).cursor_pointer()
                            .border_b_1().border_color(theme.rule.to_hsla())
                            .hover(|s| s.bg(theme.row_hover.to_hsla()))
                            .child(svg_icon(IconName::SquareTerminal.path(), 12., theme.fg_dim.to_hsla()))
                            .child(div().flex_none().text_size(px(theme.type_scale.body)).text_color(theme.fg.to_hsla()).child("Shell"))
                            .child(
                                div()
                                    .flex_1().min_w_0().font_family(MONO_FONT_FAMILY)
                                    .text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla())
                                    .overflow_hidden().text_ellipsis()
                                    .when_some(empty_row_subtitle("Shell", &shell_label), |el, text| el.child(text.to_string())),
                            )
                            .child(div().flex_none().text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla()).child("Start"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if this.selected_project.as_deref() != Some(new_pid.as_str()) {
                                    this.switch_to_project(&new_pid, None, cx);
                                }
                                this.new_terminal_tab(None, None, None, cx);
                            })),
                    );
                }
                EmptyAction::Agent { command, label } => {
                    let pid_agent = pid.clone();
                    let tip = format!("Start {label} in {}", project.name);
                    let id = SharedString::from(format!("empty-agent-{command}"));
                    let agent_kind = AgentKind::from_command(&command);
                    list = list.child(
                        h_stack(8.)
                            .id(id)
                            .h(px(28.)).px(px(8.)).cursor_pointer()
                            .border_b_1().border_color(theme.rule.to_hsla())
                            .hover(|s| s.bg(theme.row_hover.to_hsla()))
                            .tooltip(tooltip_builder(tip))
                            .child(svg_icon(agent_kind.map_or_else(|| IconName::SquareTerminal.path(), |agent| agent.icon()), 12., agent_kind.map_or_else(|| theme.fg_dim.to_hsla(), |agent| agent.icon_color(theme).to_hsla())))
                            .child(div().flex_none().text_size(px(theme.type_scale.body)).text_color(theme.fg.to_hsla()).child(label.clone()))
                            .child(
                                div()
                                    .flex_1().min_w_0().font_family(MONO_FONT_FAMILY)
                                    .text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla())
                                    .overflow_hidden().text_ellipsis()
                                    .when_some(empty_row_subtitle(&label, &command), |el, text| el.child(text.to_string())),
                            )
                            .child(div().flex_none().text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla()).child("Start"))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                if this.selected_project.as_deref() != Some(pid_agent.as_str()) {
                                    this.switch_to_project(&pid_agent, None, cx);
                                }
                                if this.settings.default_surface == DefaultSurface::Chat {
                                    this.open_new_chat_for_command(Some(&command), Some(&label), window, cx);
                                    this.status = format!("New chat session ({label})");
                                } else {
                                    this.new_terminal_tab(None, Some(command.clone()), Some(label.clone()), cx);
                                }
                            })),
                    );
                }
            }
        }
        stack = stack.child(list).child(
            div().mt(px(16.)).child(
                Button::new(*theme, "empty-new-terminal", "New terminal")
                    .primary()
                    .icon(Icon::new(IconName::Plus).with_size(px(13.)))
                    .tooltip("Choose a shell or agent")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let pos = this.last_pointer;
                        this.open_new_terminal_context(Some(menu_pid.clone()), None, pos, cx);
                    })),
            ),
        );

        stack = stack.child(
            h_stack(8.)
                .mt(px(16.))
                .text_size(px(theme.type_scale.small))
                .text_color(theme.fg_faint.to_hsla())
                .children(
                    [
                        (ShellAction::NewTerminal, "Terminal"),
                        (ShellAction::NewChat, "Chat"),
                        (ShellAction::SplitRight, "Split"),
                    ]
                    .into_iter()
                    .filter_map(|(action, label)| hint_for(action).map(|keys| (keys, label)))
                    .map(|(keys, label)| h_stack(4.).child(KbdPill::new(*theme, keys)).child(label)),
                ),
        );

        if self.smoke {
            let smoke_note = if mt_core::runtime::resolve(&mt_core::paths::user_data_dir()).is_some() {
                "Terminal pane rendered (smoke mode: shell not launched)"
            } else {
                "no terminal daemon found (set MT_DAEMON_EXE or build daemon/)"
            };
            stack = stack.child(
                div().mt(px(8.)).text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(smoke_note),
            );
        }

        div()
            .size_full().flex().flex_col().items_center().justify_center().p(px(24.))
            .child(stack)
            .into_any_element()
    }

    fn render_no_project(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        div()
            .size_full().flex().flex_col().items_center().justify_center().p(px(24.))
            .child(empty_state_badge(theme, IconName::FolderPlus))
            .child(empty_state_title(theme, "No projects yet").mt(px(16.)))
            .child(empty_state_description(theme, "Add a project folder to get started.").mt(px(8.)))
            .child(
                div().mt(px(16.)).child(
                    Button::new(*theme, "empty-add-project", "Add a folder")
                        .primary()
                        .icon(Icon::new(IconName::FolderPlus).with_size(px(13.)))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_projects(None, cx))),
                ),
            )
            .into_any_element()
    }

    fn render_pane_box(
        &self,
        pb: &pane_layout::PaneBox,
        pane_count: usize,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let anchor = pb.active.clone();
        let head_h = pb.head.h.max(f64::from(theme.metrics.pane_head_h)) as f32;
        let active_here = pb.tabs.iter().any(|id| Some(id.as_str()) == self.active_session.as_deref());
        let is_split = !pb.path.is_empty();
        let fg_faint = theme.fg_faint.to_hsla();

        let mut tabs_strip = h_stack(4.)
            .flex_1().min_w_0().overflow_hidden()
            .when(is_split && !active_here, |el| el.opacity(0.72));
        if pane_count > 1 {
            for tab_id in &pb.tabs {
                tabs_strip = tabs_strip.child(self.render_tab_chip(tab_id, &pb.active, theme, cx));
            }
        }
        let add_anchor = anchor.clone();
        let menu_anchor = anchor.clone();
        let menu_project = self.workspace.state.sessions.iter().find(|s| s.id == anchor).map(|s| s.project_id.clone());
        tabs_strip = tabs_strip
            .child(icon_button(
                theme,
                SharedString::from(format!("pane-add-{}", pb.path)),
                IconName::Plus,
                "New terminal in this pane",
                cx,
                move |this, cx| {
                    cx.stop_propagation();
                    this.new_terminal_tab(Some(add_anchor.clone()), None, None, cx);
                },
            ))
            .child(icon_button(
                theme,
                SharedString::from(format!("pane-new-menu-{}", pb.path)),
                IconName::ChevronDown,
                "New terminal menu",
                cx,
                move |this, cx| {
                    cx.stop_propagation();
                    let pos = this.last_pointer;
                    this.open_new_terminal_context(menu_project.clone(), Some(menu_anchor.clone()), pos, cx);
                },
            ));

        let (handoff_sid, split_r, split_d) = (anchor.clone(), anchor.clone(), anchor.clone());
        let pane_actions = h_stack(2.).flex_none()
            .child(icon_button(
                theme,
                SharedString::from(format!("pane-handoff-{}", pb.path)),
                IconName::ArrowUpRight,
                "Continue in a new session…",
                cx,
                move |this, cx| {
                    cx.stop_propagation();
                    this.begin_continue_in_new_session(&handoff_sid, cx);
                },
            ))
            .child(icon_button(
                theme,
                SharedString::from(format!("pane-split-r-{}", pb.path)),
                IconName::Columns2,
                "Split right",
                cx,
                move |this, cx| {
                    cx.stop_propagation();
                    this.select_tab(MainTab::Terminal, cx);
                    this.focus_or_add_session(&split_r, None, cx);
                    this.split_active_terminal(SplitSide::Right, cx);
                },
            ))
            .child(icon_button(
                theme,
                SharedString::from(format!("pane-split-d-{}", pb.path)),
                IconName::Rows2,
                "Split down",
                cx,
                move |this, cx| {
                    cx.stop_propagation();
                    this.select_tab(MainTab::Terminal, cx);
                    this.focus_or_add_session(&split_d, None, cx);
                    this.split_active_terminal(SplitSide::Bottom, cx);
                },
            ));

        let mut root = div()
            .size_full().relative().flex().flex_col().overflow_hidden()
            .when(is_split, |el| {
                el.border_1().border_color(if active_here { theme.divider.to_hsla() } else { theme.rule.to_hsla() })
            })
            .child(
                h_stack(6.)
                    .h(px(head_h)).w_full().flex_none().justify_between().px(px(8.))
                    .bg(theme.surface.to_hsla()).border_b_1().border_color(theme.rule.to_hsla())
                    .overflow_hidden()
                    .child(tabs_strip)
                    .child(pane_actions),
            );

        if let Some(status) = self.terminals.get(&pb.active).map(|t| t.status.clone()).filter(|s| s.is_problem()) {
            let retry_anchor = anchor.clone();
            root = root.child(
                h_stack(8.)
                    .justify_between().px(px(10.)).py(px(4.)).flex_none()
                    .bg(theme.surface.to_hsla()).border_b_1().border_color(theme.rule.to_hsla())
                    .text_size(px(theme.type_scale.small)).text_color(theme.danger.to_hsla())
                    .child(div().flex_1().min_w_0().text_ellipsis().child(status.message()))
                    .child(
                        Button::new(*theme, SharedString::from(format!("pane-retry-{}", pb.path)), "Retry")
                            .ghost().sm()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                if this.active_session.as_deref() != Some(retry_anchor.as_str()) {
                                    this.focus_or_add_session(&retry_anchor, None, cx);
                                }
                                this.retry_terminal(cx);
                            })),
                    ),
            );
        }

        let is_chat_pane = self.workspace.state.sessions.iter().any(|s| s.id == pb.active && super::session_registry::is_chat_surface(s));
        let body_child: AnyElement = if is_chat_pane {
            div().size_full().child(self.chat.clone()).into_any_element()
        } else if let Some(tab) = self.terminals.get(&pb.active) {
            div().size_full().child(tab.view.clone()).into_any_element()
        } else {
            div()
                .size_full().flex().items_center().justify_center()
                .text_size(px(theme.type_scale.small)).text_color(fg_faint)
                .child("Terminal is starting...")
                .into_any_element()
        };

        root.child(
            div()
                .id(gpui::ElementId::Name(SharedString::from(format!("pane-body-{}", pb.path))))
                .flex_1().min_h_0().min_w_0().relative().overflow_hidden()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    if this.active_session.as_deref() != Some(anchor.as_str()) {
                        this.focus_or_add_session(&anchor, None, cx);
                    }
                }))
                .child(body_child),
        )
        .into_any_element()
    }

    fn render_tab_chip(
        &self,
        tab_id: &str,
        pane_active: &str,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = self.workspace.state.sessions.iter().find(|s| s.id == tab_id).cloned();
        let is_chat = session.as_ref().is_some_and(super::session_registry::is_chat_surface);
        let show_chat_toggle = session.as_ref().is_some_and(session_has_chat_face);
        let chat_face_active = show_chat_toggle && self.terminal_chat_face_active(tab_id, cx);
        let tab = self.terminals.get(tab_id);
        let agent_kind = tab.and_then(|t| t.agent.as_ref()).and_then(|a| a.command.as_deref()).and_then(AgentKind::from_command)
            .or_else(|| session.as_ref().and_then(|s| s.command.as_deref()).and_then(AgentKind::from_command))
            .or_else(|| self.chat.read(cx).tab_agent(tab_id));
        let base_title = session.as_ref().map_or_else(|| tab_id.to_string(), |s| s.title.clone());
        let resolved = super::session_registry::resolved_session_title(
            &base_title,
            is_chat,
            tab.and_then(|t| t.title.as_deref()),
            self.live_titles.get(tab_id).map(String::as_str),
        );
        let label = truncate_label(&resolved, 24);
        let icon_path = agent_kind.map_or_else(|| if is_chat { IconName::MessageSquare.path() } else { IconName::SquareTerminal.path() }, |agent| agent.icon());
        let agent_tag = agent_kind.filter(|agent| !agent.title_mentions(&resolved)).map(|agent| agent.label());
        let cwd = tab.and_then(|t| t.cwd.clone()).or_else(|| session.as_ref().map(|s| s.cwd.clone())).unwrap_or_default();
        let status_text = if is_chat {
            "chat".to_string()
        } else {
            tab.map_or_else(|| "not started".to_string(), |t| t.status.message())
        };
        let agent_badge = tab.and_then(|t| t.agent.as_ref()).map(terminal_agent::badge);
        let agent_color = match agent_badge.as_ref().map(|b| b.kind) {
            Some(terminal_agent::AgentBadgeKind::NeedsInput) => theme.danger.to_hsla(),
            Some(terminal_agent::AgentBadgeKind::Working) => theme.accent.to_hsla(),
            Some(terminal_agent::AgentBadgeKind::Done) => theme.ok.to_hsla(),
            _ => theme.fg_faint.to_hsla(),
        };
        let is_active = pane_active == tab_id;
        let status_dot = match tab.map(|t| &t.status) {
            Some(TerminalStatus::Starting) => Some(theme.warn.to_hsla()),
            Some(TerminalStatus::Failed(_)) | Some(TerminalStatus::Exited { .. }) => Some(theme.danger.to_hsla()),
            Some(TerminalStatus::DryRun(_)) => Some(theme.fg_faint.to_hsla()),
            _ => None,
        };

        let store = self.chip_rects.clone();
        let (store_sid, drag_sid, mid_sid, click_sid, ctx_sid, close_sid, chat_sid) = (
            tab_id.to_string(),
            tab_id.to_string(),
            tab_id.to_string(),
            tab_id.to_string(),
            tab_id.to_string(),
            tab_id.to_string(),
            tab_id.to_string(),
        );
        let click_pane = pane_active.to_string();

        let close_button = tab_chip_close_button(theme, SharedString::from(format!("tab-close-{tab_id}")), is_active)
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.close_titlebar_tab(&close_sid, (e.position.x.as_f32(), e.position.y.as_f32()), cx);
            }));

        let chat_toggle = show_chat_toggle.then(|| {
            tab_chip_action_button(
                theme,
                SharedString::from(format!("tab-chat-{tab_id}")),
                IconName::MessageSquare,
                if chat_face_active { "Back to terminal" } else { "Open chat" },
                chat_face_active,
            )
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_terminal_chat_face(&chat_sid, window, cx);
            }))
        });

        tab_chip(theme, SharedString::from(format!("tab-chip-{tab_id}")), is_active)
            .tooltip(tooltip_builder(format!("{base_title}\n{cwd}\n{status_text}")))
            .child(
                canvas(
                    move |bounds, _, _| {
                        store.borrow_mut().insert(store_sid.clone(), UiRect::from_bounds(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute().top(px(0.)).left(px(0.)).size_full(),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.drag = Some(DragState::Tab {
                    session_id: drag_sid.clone(),
                    start_x: e.position.x.as_f32(),
                    start_y: e.position.y.as_f32(),
                    active: false,
                });
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let pos = this.last_pointer;
                this.close_titlebar_tab(&mid_sid, pos, cx);
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if is_chat {
                    this.chat.update(cx, |chat, cx| {
                        let _ = chat.focus_session(&click_sid, cx);
                    });
                }
                this.focus_or_add_session(&click_sid, Some(&click_pane), cx);
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let pos = (e.position.x.as_f32(), e.position.y.as_f32());
                if is_chat {
                    this.open_chat_session_context(&ctx_sid, pos, cx);
                } else {
                    this.open_terminal_context(&ctx_sid, pos, cx);
                }
            }))
            .child(tab_chip_icon(theme, icon_path, is_active, agent_kind.map(|agent| agent.icon_color(theme).to_hsla())))
            .child(tab_chip_label(label, is_active))
            .when_some(agent_tag, |el, tag| el.child(tab_chip_tag(theme, tag)))
            .when_some(agent_badge.and_then(|b| b.text), |el, text| {
                el.child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(agent_color).child(text))
            })
            .when_some(status_dot, |el, color| el.child(tab_chip_status_dot(color)))
            .when_some(chat_toggle, |el, button| el.child(button))
            .child(close_button)
            .into_any_element()
    }
}
