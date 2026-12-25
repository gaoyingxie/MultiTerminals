//! Sidebar workspace, project, plugin nav, and session row rendering and drag-drop.

use std::collections::HashSet;
use std::time::Duration;

use gpui::{
    div, px, svg, AnyElement, ClickEvent, Context, DragMoveEvent, FontWeight, Hsla, IntoElement,
    MouseButton, MouseDownEvent, SharedString, TimedTransformation, Transformation,
};
use gpui_component::{Icon, Sizable};
use gpui_kit::assets::IconName;
use mt_gpui_shell::notifications::NotifyKind;
use mt_gpui_theme::gpui_compat::{colored_icon, svg_icon, tooltip_builder};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{h_stack, v_stack, SectionHead, StatusDot, Tone};
use mt_workspace_model::workspaces::ProjectRecord as ModelProject;

use crate::notify;
use crate::orchestration_ui::{orphan_workers_for_project, OrchestrationSession};
use crate::terminal::TerminalStatus;
use crate::workspace::{move_project, move_workspace, sidebar_groups, SidebarGroup};

use super::session_registry::{is_session_selected, resolved_session_title, SessionEntry, SessionRegistry};
use super::*;

pub(super) fn shows_working_spinner(attention: bool, done: bool, busy: bool) -> bool { busy && !attention && !done }

/// 0.9.9's `SPINNER_SVG` open arc; asymmetric so its rotation reads at a glance.
const WORKING_ARC_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" width="12" height="12"><path d="M8 2.6a5.4 5.4 0 1 1-5.4 5.4" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"/></svg>"#;

impl AppView {
    /// Resolve the owning workspace id and 0-based index of `target_project_id` within it.
    fn project_workspace_and_index(&self, target_project_id: &str) -> Option<(String, isize)> {
        let target = self.workspace.state.projects.iter().find(|p| p.id == target_project_id)?;
        let first_ws = self.workspace.state.workspaces.first().map(|w| w.id.clone()).unwrap_or_default();
        let known: HashSet<&str> = self.workspace.state.workspaces.iter().map(|w| w.id.as_str()).collect();
        let ws = target
            .workspace_id
            .clone()
            .filter(|id| known.contains(id.as_str()))
            .unwrap_or_else(|| first_ws.clone());
        let index = self
            .workspace
            .state
            .projects
            .iter()
            .filter(|p| {
                let owner = p.workspace_id.as_deref().filter(|id| known.contains(id)).unwrap_or(first_ws.as_str());
                owner == ws
            })
            .position(|p| p.id == target_project_id)
            .unwrap_or(0) as isize;
        Some((ws, index))
    }

    fn finish_sidebar_move(&mut self, moved: bool, label: &str, cx: &mut Context<Self>) {
        if moved {
            self.groups = sidebar_groups(&self.workspace.state);
            self.status = label.to_string();
            self.persist_state();
        }
        cx.notify();
    }

    fn drop_project_onto_workspace(&mut self, dragged_id: &str, workspace_id: &str, cx: &mut Context<Self>) {
        let count = sidebar_groups(&self.workspace.state)
            .iter()
            .find(|g| g.workspace.id == workspace_id)
            .map_or(0, |g| g.projects.len() as isize);
        let index = self
            .pending_project_drop
            .take()
            .filter(|(d, ws, _)| d == dragged_id && ws == workspace_id)
            .map_or(count, |(_, _, i)| i);
        let moved = move_project(&mut self.workspace.state, dragged_id, workspace_id, index);
        self.finish_sidebar_move(moved, "Project moved", cx);
    }

    fn drop_project_onto_project(&mut self, dragged_id: &str, target_project_id: &str, cx: &mut Context<Self>) {
        let Some((workspace_id, base_index)) = self.project_workspace_and_index(target_project_id) else {
            return;
        };
        let index = self
            .pending_project_drop
            .take()
            .filter(|(d, t, _)| d == dragged_id && t == target_project_id)
            .map_or(base_index, |(_, _, i)| i);
        let moved = move_project(&mut self.workspace.state, dragged_id, &workspace_id, index);
        self.finish_sidebar_move(moved, "Project moved", cx);
    }

    fn drop_workspace_onto(&mut self, dragged_id: &str, target_id: &str, cx: &mut Context<Self>) {
        let base = self.workspace.state.workspaces.iter().position(|w| w.id == target_id).unwrap_or(0) as isize;
        let to_index = self
            .pending_workspace_drop
            .take()
            .filter(|(d, t, _)| d == dragged_id && t == target_id)
            .map_or(base, |(_, _, i)| i);
        let moved = move_workspace(&mut self.workspace.state, dragged_id, to_index);
        self.finish_sidebar_move(moved, "Workspace moved", cx);
    }

    pub(super) fn render_sidebar(&self, theme: &GraphiteTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let chat_slots = self.chat.read(cx).project_chat_slots();
        let active_chat = self.chat.read(cx).active_tab_id();
        let registry = self.session_registry(&chat_slots, active_chat.as_deref(), self.active_tab == MainTab::Chat);
        let mut list = v_stack(1.).id("sidebar-list").flex_none().min_h_0().px(px(8.)).pb(px(4.));
        for (index, group) in self.groups.iter().enumerate() {
            list = list.child(self.render_workspace_band(group, index == 0, theme, cx));
            if group.workspace.collapsed {
                continue;
            }
            if group.projects.is_empty() {
                list = list.child(
                    div()
                        .pl(px(28.)).pr(px(8.)).py(px(4.))
                        .text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla())
                        .child("No projects"),
                );
            }
            for project in &group.projects {
                list = list.child(self.render_project_row(project, &registry, theme, cx));
            }
        }

        let start_width = self.settings.sidebar_width as f32;
        let resizer = div()
            .id("sidebar-resizer")
            .absolute().top(px(0.)).right(px(0.)).w(px(4.)).h_full().cursor_col_resize()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.drag = Some(DragState::SidebarResize { start_x: e.position.x.as_f32(), start_width });
                cx.notify();
            }));


        let header = h_stack(0.).flex_none().h(px(32.)).px(px(12.)).child(
            SectionHead::new(*theme, "Projects")
                .count(self.workspace.state.projects.len())
                .right(
                    h_stack(4.)
                        .child(icon_button(theme, SharedString::from("sidebar-refresh-git"), IconName::RefreshCw, "Refresh git status", cx, |this, cx| {
                            this.refresh_all_git();
                            this.status = "Refreshed git status".to_string();
                            cx.notify();
                        }))
                        .child(icon_button(theme, SharedString::from("sidebar-collapse-all"), IconName::ChevronsDownUp, "Collapse all projects", cx, |this, cx| {
                            this.toggle_collapse_all_workspaces();
                            cx.notify();
                        }))
                        .child(icon_button(theme, SharedString::from("sidebar-add-group"), IconName::Plus, "New workspace", cx, |this, cx| {
                            this.prompt_new_workspace(cx);
                        })),
                ),
        );
        let gear_active = self.menu_open;
        let footer = h_stack(0.)
            .flex_none().justify_between().h(px(34.)).px(px(8.))
            .border_t_1().border_color(theme.rule.to_hsla())
            .child(
                div()
                    .id("sidebar-settings")
                    .relative().flex().items_center().justify_center()
                    .size(px(26.)).rounded(px(theme.metrics.radius)).cursor_pointer()
                    .when(gear_active, |el| el.bg(theme.row_active.to_hsla()))
                    .hover(|s| s.bg(theme.row_hover.to_hsla()))
                    .tooltip(tooltip_builder("Settings"))
                    .child(colored_icon(IconName::Settings, 14., if gear_active { theme.fg.to_hsla() } else { theme.fg_dim.to_hsla() }))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_gear_menu(cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.toggle_gear_menu(cx);
                    })),
            );

        let section_box = |sec: AnyElement| {
            div().flex_none().border_b_1().border_color(theme.rule.to_hsla()).child(sec)
        };

        div()
            .w(px(self.settings.sidebar_width as f32)).h_full().flex_none().relative()
            .flex().flex_col().bg(theme.surface.to_hsla())
            .border_r_1().border_color(theme.rule.to_hsla()).overflow_hidden()
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1().min_h_0().overflow_y_scroll().flex().flex_col()
                    .children(
                        self.plugins
                            .render_sidebar_sections(&self.settings, self.active_tab, cx)
                            .into_iter()
                            .map(section_box),
                    )
                    .child(header)
                    .child(list),
            )
            .child(footer)
            .child(resizer)
    }

    fn render_workspace_band(&self, group: &SidebarGroup, is_first: bool, theme: &GraphiteTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let ws = group.workspace.clone();
        let (ws_toggle, ws_toggle_name, ws_add, ws_drop, ws_drop_proj, ws_move, ws_ctx) = (
            ws.id.clone(), ws.id.clone(), ws.id.clone(), ws.id.clone(), ws.id.clone(), ws.id.clone(), ws.id.clone(),
        );
        let collapsed = ws.collapsed;
        let drag = WorkspaceDrag { workspace_id: ws.id.clone(), label: format!("Workspace: {}", ws.name) };
        let ws_group = SharedString::from(format!("ws-band-{}", ws.id));

        h_stack(4.)
            .id(gpui::ElementId::Name(SharedString::from(format!("workspace-{}", ws.id))))
            .group(ws_group)
            .when(!is_first, |el| el.mt(px(8.))).h(px(24.)).pl(px(8.)).pr(px(4.)).rounded(px(theme.metrics.radius))
            .hover(|s| s.bg(theme.row_hover.to_hsla()))
            .on_drag(drag, |d: &WorkspaceDrag, _, _, cx| cx.new(|_| DragPreviewView { label: SharedString::from(d.label.clone()) }))
            .on_drag_move::<WorkspaceDrag>(cx.listener(move |this, e: &DragMoveEvent<WorkspaceDrag>, _, cx| {
                let Some(d) = e.dragged_item().downcast_ref::<WorkspaceDrag>() else { return };
                let base = this.workspace.state.workspaces.iter().position(|w| w.id == ws_move).unwrap_or(0) as isize;
                let mid = e.bounds.origin.y.as_f32() + e.bounds.size.height.as_f32() / 2.0;
                let idx = base + i32::from(e.event.position.y.as_f32() > mid) as isize;
                this.pending_workspace_drop = Some((d.workspace_id.clone(), ws_move.clone(), idx));
                cx.notify();
            }))
            .on_drop::<WorkspaceDrag>(cx.listener(move |this, d: &WorkspaceDrag, _, cx| this.drop_workspace_onto(&d.workspace_id, &ws_drop, cx)))
            .on_drop::<ProjectDrag>(cx.listener(move |this, d: &ProjectDrag, _, cx| this.drop_project_onto_workspace(&d.project_id, &ws_drop_proj, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.open_workspace_context(&ws_ctx, collapsed, (e.position.x.as_f32(), e.position.y.as_f32()), cx);
            }))
            .child(icon_button(
                theme,
                SharedString::from(format!("ws-toggle-{}", ws.id)),
                if collapsed { IconName::ChevronRight } else { IconName::ChevronDown },
                if collapsed { "Expand workspace" } else { "Collapse workspace" },
                cx,
                move |this, cx| {
                    cx.stop_propagation();
                    this.toggle_workspace(&ws_toggle, cx);
                },
            ))
            .child(
                div()
                    .id(gpui::ElementId::Name(SharedString::from(format!("ws-name-{}", ws.id))))
                    .flex_1().min_w_0().cursor_pointer()
                    .text_size(px(theme.type_scale.small)).font_weight(FontWeight::MEDIUM)
                    .text_color(theme.fg_dim.to_hsla()).text_ellipsis()
                    .child(ws.name.clone())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.toggle_workspace(&ws_toggle_name, cx);
                    })),
            )
            .child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(group.projects.len().to_string()))
            .child(icon_button(
                theme,
                SharedString::from(format!("ws-add-{}", ws.id)),
                IconName::FolderPlus,
                format!("Add project to {}", ws.name),
                cx,
                move |this, cx| {
                    cx.stop_propagation();
                    this.pick_projects(Some(ws_add.clone()), cx);
                },
            ))
    }

    fn render_project_row(
        &self,
        project: &ModelProject,
        registry: &SessionRegistry<'_>,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.selected_project.as_deref() == Some(project.id.as_str());
        let (pid_sel, pid_ctx, pid_menu, pid_tog, pid_new, pid_drop, pid_move) = (
            project.id.clone(), project.id.clone(), project.id.clone(), project.id.clone(),
            project.id.clone(), project.id.clone(), project.id.clone(),
        );
        let meta = self.git_meta.get(&project.id);
        let branch = crate::git_meta::branch_for(&project.path, meta);
        let dirty = meta.and_then(|m| m.dirty).unwrap_or(false);
        let proj_group = SharedString::from(format!("proj-row-{}", project.id));
        let sessions = registry.sidebar_entries(&project.id);

        let header = h_stack(4.)
            .id(gpui::ElementId::Name(SharedString::from(format!("project-header-{}", project.id))))
            .group(proj_group.clone())
            .h(px(28.)).pl(px(12.)).pr(px(4.)).rounded(px(theme.metrics.radius))
            .hover(|s| s.bg(theme.row_hover.to_hsla()))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.open_project_context(&pid_ctx, (e.position.x.as_f32(), e.position.y.as_f32()), cx);
            }))
            .child(icon_button(
                theme,
                SharedString::from(format!("project-toggle-{}", project.id)),
                if project.collapsed { IconName::ChevronRight } else { IconName::ChevronDown },
                if project.collapsed { "Expand project" } else { "Collapse project" },
                cx,
                move |this, cx| {
                    cx.stop_propagation();
                    this.toggle_project(&pid_tog, cx);
                },
            ))
            .child(
                h_stack(4.)
                    .id(gpui::ElementId::Name(SharedString::from(format!("project-open-{}", project.id))))
                    .flex_1().min_w_0().cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.select_project(pid_sel.clone(), cx);
                    }))
                    .child(
                        Icon::new(if project.collapsed { IconName::Folder } else { IconName::FolderOpen })
                            .with_size(px(14.))
                            .text_color(if selected { theme.fg_dim.to_hsla() } else { theme.fg_faint.to_hsla() }),
                    )
                    .child(
                        div()
                            .flex_1().min_w_0().text_size(px(theme.type_scale.body))
                            .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                            .text_color(theme.fg.to_hsla())
                            .text_ellipsis()
                            .child(project.name.clone()),
                    ),
            )
            .when_some(branch, |el, branch| {
                el.child(
                    h_stack(4.)
                        .flex_none().max_w(px(78.))
                        .child(Icon::new(IconName::GitBranch).with_size(px(12.)).text_color(theme.fg_faint.to_hsla()))
                        .child(div().min_w_0().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).text_ellipsis().child(branch)),
                )
            })
            .when(dirty, |el| el.child(StatusDot::tone(theme, Tone::Warn).size(5.0)))
            .when(!sessions.is_empty(), |el| {
                el.child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(sessions.len().to_string()))
            })
            .child(
                h_stack(1.)
                    .flex_none().opacity(0.0).group_hover(proj_group, |s| s.opacity(1.0))
                    .child(icon_button(
                        theme,
                        SharedString::from(format!("project-new-{}", project.id)),
                        IconName::Plus,
                        "New terminal in project",
                        cx,
                        move |this, cx| {
                            cx.stop_propagation();
                            let pos = this.last_pointer;
                            this.open_new_terminal_context(Some(pid_new.clone()), None, pos, cx);
                        },
                    ))
                    .child(icon_button(
                        theme,
                        SharedString::from(format!("project-menu-{}", project.id)),
                        IconName::Ellipsis,
                        "Project actions",
                        cx,
                        move |this, cx| {
                            cx.stop_propagation();
                            let pos = this.last_pointer;
                            this.open_project_context(&pid_menu, pos, cx);
                        },
                    )),
            );
        let all_sessions: Vec<OrchestrationSession> = registry.sessions.iter().map(OrchestrationSession::from_session)
            .chain(registry.chat_slots.iter().map(|(id, _)| OrchestrationSession::new(id, None))).collect();
        let all_workers = self.orch.read(cx).workers();
        let orphans = orphan_workers_for_project(&all_workers, &all_sessions, &project.path);
        let orphan_group = (!orphans.is_empty()).then(|| self.orch.update(cx, |ui, cx| ui.render_sidebar_orphans(&project.id, &orphans, theme, cx))).flatten();
        let project_body = (!project.collapsed && (!sessions.is_empty() || orphan_group.is_some())).then(|| {
            v_stack(1.)
                .relative().pl(px(theme.metrics.indent + 2.))
                .child(div().absolute().left(px(28.)).top(px(2.)).bottom(px(4.)).w(px(1.)).bg(theme.rule.to_hsla()))
                .children(sessions.iter().map(|e| self.render_project_session_row(e, theme, cx)))
                .children(orphan_group)
        });
        let drag = ProjectDrag { project_id: project.id.clone(), label: project.name.clone() };
        v_stack(1.)
            .id(gpui::ElementId::Name(SharedString::from(format!("project-{}", project.id))))
            .relative().px(px(2.)).pt(px(2.)).rounded(px(theme.metrics.radius))
            .on_drag(drag, |d: &ProjectDrag, _, _, cx| cx.new(|_| DragPreviewView { label: SharedString::from(d.label.clone()) }))
            .on_drag_move::<ProjectDrag>(cx.listener(move |this, e: &DragMoveEvent<ProjectDrag>, _, cx| {
                let Some(d) = e.dragged_item().downcast_ref::<ProjectDrag>() else { return };
                let Some((_, base)) = this.project_workspace_and_index(&pid_move) else { return };
                let mid = e.bounds.origin.y.as_f32() + e.bounds.size.height.as_f32() / 2.0;
                let idx = base + i32::from(e.event.position.y.as_f32() > mid) as isize;
                this.pending_project_drop = Some((d.project_id.clone(), pid_move.clone(), idx));
                cx.notify();
            }))
            .on_drop::<ProjectDrag>(cx.listener(move |this, d: &ProjectDrag, _, cx| this.drop_project_onto_project(&d.project_id, &pid_drop, cx)))
            .child(header)
            .children(project_body)
            .child(div().absolute().left(px(18.)).top(px(-1.)).bottom(px(-1.)).w(px(1.)).bg(theme.rule.to_hsla()))
    }

    fn render_session_mark(
        icon_path: SharedString,
        icon_color: Hsla,
        has_attention: bool,
        has_done: bool,
        show_spinner: bool,
        theme: &GraphiteTheme,
    ) -> AnyElement {
        // 0.9.9's left status slot (`glyphFor`): every status lives beside the row icon, never on the right.
        // Working = spinning arc + agent mark; done = bell alone in `--done`; attention = warn alert + mark.
        // The arc uses a scene-level timed transformation (0.9.9's `mt-spin` 0.9s linear turn), which animates
        // on the window's scene without re-rendering AppView — so it never reintroduces a 60fps view spin loop.
        if has_attention {
            return h_stack(3.)
                .flex_none()
                .child(colored_icon(IconName::CircleAlert, 12., theme.warn.to_hsla()))
                .child(svg_icon(icon_path, 12., icon_color))
                .into_any_element();
        }
        if has_done {
            return colored_icon(IconName::Bell, 12., theme.done.to_hsla()).into_any_element();
        }
        if show_spinner {
            let arc = svg()
                .data(WORKING_ARC_SVG)
                .size(px(12.))
                .flex_shrink_0()
                .text_color(icon_color)
                .with_timed_transformation(TimedTransformation::rotation(
                    Duration::from_millis(900),
                    Transformation::default(),
                ));
            return h_stack(3.)
                .flex_none()
                .child(div().flex_none().size(px(12.)).child(arc))
                .child(svg_icon(icon_path, 12., icon_color))
                .into_any_element();
        }
        svg_icon(icon_path, 12., icon_color).into_any_element()
    }
    pub(super) fn session_agent_kind(&self, entry: &SessionEntry, cx: &mut Context<Self>) -> Option<AgentKind> {
        let term = self.terminals.get(&entry.id).and_then(|t| t.agent.as_ref()).and_then(|a| a.command.as_deref()).and_then(AgentKind::from_command);
        term.or_else(|| entry.command.as_deref().and_then(AgentKind::from_command)).or_else(|| self.chat.read(cx).tab_agent(&entry.id))
    }

    fn render_project_session_row(&self, entry: &SessionEntry, theme: &GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let is_chat = entry.is_chat;
        let active_chat_tab = self.chat.read(cx).active_tab_id();
        let active = is_session_selected(
            entry,
            self.active_tab,
            self.chat_workspace_visible(cx),
            self.active_session.as_deref(),
            active_chat_tab.as_deref(),
            !is_chat && self.terminal_chat_face_active(&entry.id, cx),
        );
        let term = self.terminals.get(&entry.id);
        let agent_kind = self.session_agent_kind(entry, cx);
        let title = resolved_session_title(
            &entry.title,
            is_chat,
            term.and_then(|t| t.title.as_deref()),
            self.live_titles.get(&entry.id).map(String::as_str),
        );
        let status_text = if is_chat {
            if active { "active chat".to_string() } else { "chat".to_string() }
        } else {
            term.map_or_else(|| "not started".to_string(), |t| t.status.message())
        };
        let unread_kind = self.attention.unread_kind(&notify::session_attention_key(&entry.id));
        let agent_snap = term.and_then(|t| t.agent.as_ref());
        let has_attention = unread_kind == Some(NotifyKind::NeedsInput) || agent_snap.is_some_and(|a| a.attention);
        let has_done = !has_attention && (unread_kind == Some(NotifyKind::Done) || agent_snap.is_some_and(|a| a.done));
        let is_busy = agent_snap.is_some_and(|a| a.busy) || self.chat.read(cx).tab_busy(&entry.id);
        let is_dead = !is_chat && term.is_some_and(|t| matches!(t.status, TerminalStatus::Exited { .. } | TerminalStatus::Failed(_) | TerminalStatus::DryRun(_)));
        let show_spinner = !is_dead && shows_working_spinner(has_attention, has_done, is_busy);

        let (sid_drag, sid_mid, sid_focus, sid_ctx, sid_close) = (
            entry.id.clone(), entry.id.clone(), entry.id.clone(), entry.id.clone(), entry.id.clone(),
        );
        let sess_group = SharedString::from(format!("sess-row-{}", entry.id));
        let (icon_path, icon_color) = agent_kind.map_or_else(|| (if is_chat { IconName::MessageSquare.path() } else { IconName::SquareTerminal.path() }, if active { theme.fg_dim.to_hsla() } else { theme.fg_faint.to_hsla() }), |agent| (agent.icon(), agent.icon_color(theme).to_hsla()));
        let row = h_stack(4.)
            .id(gpui::ElementId::Name(SharedString::from(format!("session-row-{}", entry.id))))
            .group(sess_group.clone())
            .relative().h(px(28.)).pl(px(24.)).pr(px(4.)).rounded(px(theme.metrics.radius_lg)).cursor_pointer()
            .when(active, |el| {
                el.bg(theme.session_active.to_hsla()).child(
                    div().absolute().left(px(4.)).top(px(6.)).bottom(px(6.)).w(px(2.)).rounded(px(1.)).bg(theme.accent.to_hsla()),
                )
            })
            .hover(|s| s.bg(theme.row_hover.to_hsla()))
            .tooltip(tooltip_builder(format!("{} — {} — {}", entry.title, entry.cwd, status_text)))
            .child(Self::render_session_mark(icon_path, icon_color, has_attention, has_done, show_spinner, theme))
            .child(
                div()
                    .flex_1().min_w_0().text_size(px(theme.type_scale.base_md))
                    .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if active { theme.fg.to_hsla() } else if is_dead { theme.fg_faint.to_hsla() } else { theme.fg_dim.to_hsla() })
                    .text_ellipsis().child(title),
            )
            .child(
                div()
                    .flex_none().opacity(if active { 0.85 } else { 0.0 })
                    .group_hover(sess_group, |s| s.opacity(1.0))
                    .child(icon_button(
                        theme,
                        SharedString::from(format!("session-close-{sid_close}")),
                        IconName::X,
                        if is_chat { "Close chat" } else { "Close terminal" },
                        cx,
                        move |this, cx| {
                            cx.stop_propagation();
                            let pos = this.last_pointer;
                            this.close_titlebar_tab(&sid_close, pos, cx);
                        },
                    )),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                if is_chat { return; }
                this.drag = Some(DragState::Tab {
                    session_id: sid_drag.clone(),
                    start_x: e.position.x.as_f32(),
                    start_y: e.position.y.as_f32(),
                    active: false,
                });
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let pos = this.last_pointer;
                this.close_titlebar_tab(&sid_mid, pos, cx);
            }))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.activate_titlebar_tab(&sid_focus, window, cx);
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let pos = (e.position.x.as_f32(), e.position.y.as_f32());
                if is_chat {
                    this.open_chat_session_context(&sid_ctx, pos, cx);
                } else {
                    this.open_terminal_context(&sid_ctx, pos, cx);
                }
            }));

        let orch_session = OrchestrationSession::new(entry.id.clone(), entry.conversation_id.as_deref());
        let group = self.orch.update(cx, |ui, orch_cx| ui.render_sidebar_group(&orch_session, theme, orch_cx));
        v_stack(2.).child(row).children(group).into_any_element()
    }
}
