//! Rendering helpers, toolbar, popups, dialogs, queue strip and side panels for [`ChatWorkspace`].

use std::hash::{Hash, Hasher};

use mt_gpui_chat::model::delivery::AttemptState;
use mt_gpui_ui::{h_stack, v_stack};
use mt_gpui_theme::gpui_compat::svg_icon;

use super::*;

fn toolbar_icon_button(
    id: SharedString,
    icon: IconName,
    tooltip: impl Into<SharedString>,
    color: Hsla,
    hover_bg: Hsla,
    cx: &mut Context<ChatWorkspace>,
    handler: impl Fn(&mut ChatWorkspace, &ClickEvent, &mut Window, &mut Context<ChatWorkspace>) + 'static,
) -> AnyElement {
    let tooltip = tooltip.into();
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(px(5.))
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(Icon::new(icon).with_size(px(14.)).text_color(color))
        .on_click(cx.listener(handler))
        .into_any_element()
}

fn weak_btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    weak: &gpui::WeakEntity<ChatWorkspace>,
    f: impl Fn(&mut ChatWorkspace, &mut Window, &mut Context<ChatWorkspace>) + 'static,
) -> Button {
    let weak = weak.clone();
    let btn = Button::new(id.into()).small().label(label.into());
    let btn = if primary { btn.primary() } else { btn.ghost() };
    btn.on_click(move |_: &ClickEvent, window, cx| {
        let _ = weak.update(cx, |this, cx| f(this, window, cx));
    })
}

fn muted_text(theme: GraphiteTheme, text: impl Into<SharedString>) -> gpui::Div {
    div().text_color(theme.fg_faint.to_hsla()).child(text.into())
}

pub(super) fn status_dot_el(color: Hsla) -> gpui::Div {
    div().flex_none().size(px(6.)).rounded_full().bg(color)
}

pub(super) fn pill_chip(text: impl Into<SharedString>, color: Hsla, wash: Hsla, theme: &GraphiteTheme) -> gpui::Div {
    div().flex_none().px(px(5.)).py(px(1.)).rounded(px(3.)).bg(wash).text_size(px(theme.type_scale.micro)).text_color(color).child(text.into())
}

pub(super) fn muted_line(text: impl Into<SharedString>, theme: &GraphiteTheme) -> gpui::Div {
    div().px(px(8.)).py(px(4.)).min_w_0().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(text.into())
}

pub(super) fn popup_search_bar(
    id: &'static str, filter: &Entity<InputState>, focused: bool, theme: &GraphiteTheme,
    cx: &mut Context<ChatWorkspace>,
    on_down: impl Fn(&mut ChatWorkspace, &gpui::MouseDownEvent, &mut Window, &mut Context<ChatWorkspace>) + 'static,
) -> AnyElement {
    let border = if focused { theme.accent } else { theme.rule }.to_hsla();
    h_stack(6.0).id(id).h(px(28.)).px(px(8.)).rounded(px(5.)).bg(theme.canvas.to_hsla()).border_1().border_color(border)
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(on_down))
        .child(Icon::new(IconName::Search).with_size(px(13.)).text_color(theme.fg_faint.to_hsla()))
        .child(div().flex_1().min_w_0().child(
            Input::new(filter).small().appearance(false).bordered(false).cleanable(true)
                .text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla()),
        ))
        .into_any_element()
}

/// Bot id for the inline Reset Main shortcut when the slot is the bot's Main
/// Coordinator thread (`None` for Task / normal Bot Chat / project Chat).
pub(super) fn bot_main_reset_bot_id(bot_id: Option<&str>, bot_is_main: bool) -> Option<&str> {
    bot_is_main.then_some(bot_id).flatten()
}

/// One button on the right side of the chat toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolbarButton {
    Find,
    History,
    Review,
    SideChat,
    Capabilities,
    PptxReviewer,
    Continue,
}

/// The toolbar's buttons, in draw order.
pub(super) const TOOLBAR_BUTTONS: [ToolbarButton; 7] = [
    ToolbarButton::Find,
    ToolbarButton::History,
    ToolbarButton::Review,
    ToolbarButton::SideChat,
    ToolbarButton::Capabilities,
    ToolbarButton::PptxReviewer,
    ToolbarButton::Continue,
];

impl ToolbarButton {
    pub(super) fn id(self) -> String {
        match self {
            ToolbarButton::Find => "chat-find-open".into(),
            ToolbarButton::History => "chat-history".into(),
            ToolbarButton::Review => "chat-review".into(),
            ToolbarButton::SideChat => format!("chat-panel-{:?}", SidePanel::Side),
            ToolbarButton::Capabilities => "chat-capabilities".into(),
            ToolbarButton::PptxReviewer => "chat-pptx-reviewer".into(),
            ToolbarButton::Continue => "chat-continue".into(),
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            ToolbarButton::Find => IconName::Search,
            ToolbarButton::History => IconName::Clock,
            ToolbarButton::Review => IconName::GitPullRequest,
            ToolbarButton::SideChat => IconName::PanelRight,
            ToolbarButton::Capabilities => IconName::Sparkles,
            ToolbarButton::PptxReviewer => IconName::FileText,
            ToolbarButton::Continue => IconName::CornerUpRight,
        }
    }

    pub(super) fn tooltip(self) -> &'static str {
        match self {
            ToolbarButton::Find => "Find in chat (Ctrl+F)",
            ToolbarButton::History => "Resume a past session",
            ToolbarButton::Review => "Review git changes",
            ToolbarButton::SideChat => "Side chat",
            ToolbarButton::Capabilities => "MCP servers and skills",
            ToolbarButton::PptxReviewer => "Review presentation (Ctrl+Shift+O)",
            ToolbarButton::Continue => "Continue in a new session…",
        }
    }

    pub(super) fn panel(self) -> Option<SidePanel> {
        matches!(self, ToolbarButton::SideChat).then_some(SidePanel::Side)
    }
}

pub(super) fn picker_tab_visible(
    picker_tab: Option<&str>,
    active_tab: Option<&str>,
    side_tab: Option<&str>,
) -> bool {
    picker_tab.is_none_or(|id| active_tab == Some(id) || side_tab == Some(id))
}

pub(super) fn clear_dismissed_popup_flags(
    dismissed_picker: &mut Option<(PickerMenu, String)>,
    dismissed_cap: &mut Option<String>,
) -> bool {
    let picker = dismissed_picker.take().is_some();
    let cap = dismissed_cap.take().is_some();
    picker || cap
}

impl Render for ChatWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        if self.cap_open && self.cap_anchor.is_none() {
            let pos = window.mouse_position();
            self.cap_anchor = Some((pos.x.as_f32().round() as i32, pos.y.as_f32().round() as i32));
        }
        if self
            .resume_picker
            .as_ref()
            .is_some_and(|picker| self.session_index(&picker.tab_id).is_none())
        {
            self.resume_picker = None;
        }
        super::resume::sync_resume_ui(self, window, cx);

        let active_tab = self.active_slot().map(|slot| slot.state.tab_id.clone());
        let side_tab = (self.panel == Some(SidePanel::Side))
            .then(|| self.active_side_slot_index().map(|i| self.sessions[i].state.tab_id.clone()))
            .flatten();
        if !picker_tab_visible(self.picker_tab_id.as_deref(), active_tab.as_deref(), side_tab.as_deref()) {
            self.picker = None;
            self.picker_anchor = None;
            self.picker_tab_id = None;
        }
        if self.cap_tab_id.as_deref().is_some_and(|id| active_tab.as_deref() != Some(id)) {
            self.cap_open = false;
            self.cap_anchor = None;
            self.cap_tab_id = None;
        }
        if let Some((question, reply)) = self.pending_side.take() {
            let main_index = self.active;
            if let Some(side_index) = self.open_side_chat(window, cx) {
                let side_tab = self.sessions[side_index].state.tab_id.clone();
                if self.sessions.get(main_index).is_some_and(|m| !m.state.side) {
                    self.active = main_index;
                }
                self.panel = Some(SidePanel::Side);
                self.sessions[side_index].state.reply_target = reply.clone();
                self.sessions[side_index]
                    .view
                    .update(cx, |view, cx| view.set_reply_target(reply, cx));
                self.send_submission(&side_tab, &question, &[], cx);
            }
        }
        for index in 0..self.sessions.len() {
            if let Some(text) = self.sessions[index].state.take_pending_composer() {
                self.sessions[index]
                    .view
                    .update(cx, |view, cx| view.set_composer_draft(&text, window, cx));
            }
        }

        let mut left = div().flex_1().min_w_0().min_h_0().flex().flex_col();
        if let Some(slot) = self.sessions.get(self.active) {
            left = left.child(div().flex_1().min_h_0().min_w_0().child(slot.view.clone()));
        }
        let mut body = div().flex_1().min_h_0().flex().flex_row().overflow_hidden().child(left);
        if let Some(panel) = self.panel {
            body = body.child(self.render_panel(panel, theme, cx));
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.canvas.to_hsla())
            .text_color(theme.fg.to_hsla())
            .child(self.render_toolbar(theme, cx))
            .child(self.render_dialogs(theme, window, cx))
            .child(body)
            .child(self.render_picker_popup(theme, cx))
            .child(super::capabilities_popover::render_capabilities_popover(self, theme, window, cx))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, window, cx| {
                this.defer_clear_dismissed_popups(window, cx);
            }))
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(|this, _: &gpui::MouseUpEvent, window, cx| {
                this.defer_clear_dismissed_popups(window, cx);
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _w, cx| {
                if event.keystroke.key == "escape" && this.dismiss_transient_popups(cx) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
    }
}

impl ChatWorkspace {
    fn active_side_slot_index(&self) -> Option<usize> {
        let parent_tab = self
            .sessions
            .get(self.active)
            .filter(|slot| !slot.state.side)
            .map(|slot| slot.state.tab_id.as_str());
        self.sessions.iter().enumerate().find_map(|(index, slot)| {
            (slot.state.side
                && index != self.active
                && parent_tab.is_none_or(|parent| {
                    super::workspace_sessions::side_belongs_to_parent(
                        parent,
                        slot.state.side_parent.as_deref(),
                        &slot.state.tab_id,
                        slot.state.side_ordinal,
                    )
                }))
            .then_some(index)
        })
    }

    fn render_toolbar(&self, theme: GraphiteTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let (hover_bg, accent, fg_dim, fg_faint) = (
            theme.row_hover.to_hsla(),
            theme.accent.to_hsla(),
            theme.fg_dim.to_hsla(),
            theme.fg_faint.to_hsla(),
        );
        let zoom = self.zoom;
        let (cwd, busy, errored, cap_summary) = self.active_slot().map_or_else(
            || (String::new(), false, false, String::new()),
            |slot| (slot.state.cwd_label(), slot.state.busy || slot.state.approval.is_some(), slot.state.error.is_some() || slot.state.exited.is_some(), slot.state.capabilities_summary()),
        );
        let dot_color = if errored { theme.danger } else if busy { theme.accent } else { theme.fg_faint };
        let active_agent = self.active_slot().map(|slot| slot.state.agent);
        let mut left = h_stack(7.0 * zoom).flex_1().min_w_0()
            .child(div().flex_none().size(px(20.0 * zoom)).rounded(px(6.)).bg(hover_bg).flex().items_center().justify_center()
                .child(svg_icon(active_agent.map_or_else(|| IconName::Bot.path(), |agent| agent.icon()), 13.0 * zoom, active_agent.map_or(fg_dim, |agent| agent.icon_color(&theme).to_hsla()))))
            .child(div().flex_none().size(px(7.)).rounded_full().bg(dot_color.to_hsla()));
        if let Some(agent) = active_agent {
            left = left.child(div().flex_none().font_weight(FontWeight::MEDIUM).text_size(px(theme.type_scale.base_sm)).text_color(fg_dim).child(agent.label()));
        }
        if let Some(reset_bot_id) = self.active_slot().and_then(|s| bot_main_reset_bot_id(s.state.bot_id.as_deref(), s.bot_is_main).map(str::to_string)) {
            left = left.child(toolbar_icon_button("chat-reset-bot-main".into(), IconName::RefreshCw, "Reset Main context", fg_dim, hover_bg, cx, move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(ChatWorkspaceEvent::ResetBotMain { bot_id: reset_bot_id.clone() });
                cx.notify();
            }));
        }
        if !cwd.is_empty() {
            left = left.child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().text_size(px(theme.type_scale.micro)).text_color(fg_faint).child(cwd));
        }

        let mut right = h_stack(2.0).flex_none();
        if busy {
            right = right.child(toolbar_icon_button("chat-abort".into(), IconName::Square, "Stop generation", theme.danger.to_hsla(), hover_bg, cx, |this, _, _, cx| {
                let idx = this.active;
                this.abort_session(idx, cx);
            }));
        }

        let cap_warn = self.active_slot().is_some_and(|s| s.state.capability_pill_has_warning());
        let is_bot = self.active_is_bot();
        for button in TOOLBAR_BUTTONS {
            if button == ToolbarButton::Review && is_bot {
                continue;
            }
            if button == ToolbarButton::PptxReviewer && !self.pptx_reviewer_enabled {
                continue;
            }
            let tip: SharedString = match button {
                ToolbarButton::Capabilities if cap_warn => format!("{cap_summary} — some MCP servers need attention").into(),
                ToolbarButton::Capabilities if !cap_summary.is_empty() => cap_summary.clone().into(),
                other => other.tooltip().into(),
            };
            let color = match button {
                ToolbarButton::Capabilities if self.cap_open => accent,
                ToolbarButton::Capabilities if cap_warn => theme.warn.to_hsla(),
                _ if button.panel().is_some_and(|p| self.panel == Some(p)) => accent,
                _ => fg_dim,
            };
            right = right.child(toolbar_icon_button(button.id().into(), button.icon(), tip, color, hover_bg, cx, move |this, _, window, cx| match button {
                ToolbarButton::Find => this.open_find(window, cx),
                ToolbarButton::History => this.open_resume_picker_for_active(cx),
                ToolbarButton::Review => {
                    if let Some(slot) = this.active_slot() {
                        cx.emit(ChatWorkspaceEvent::OpenReview {
                            tab_id: slot.state.tab_id.clone(),
                            cwd: slot.state.cwd.clone(),
                        });
                    }
                }
                ToolbarButton::SideChat => if this.panel != Some(SidePanel::Side) { this.open_side_panel(window, cx); } else { this.toggle_panel(SidePanel::Side, cx); },
                ToolbarButton::Capabilities => this.toggle_capabilities(window, cx),
                ToolbarButton::PptxReviewer => {
                    cx.emit(ChatWorkspaceEvent::OpenPptxReviewer);
                }
                ToolbarButton::Continue => this.begin_continuation(cx),
            }));
        }

        let head_max_w = self.chat_width.map_or(1080.0, |w| w.min(1080.0));
        div().flex_none().w_full().flex().flex_row().justify_center().bg(theme.canvas.to_hsla()).border_b_1().border_color(theme.rule.to_hsla())
            .child(h_stack(8.0).w_full().max_w(px(head_max_w)).h(px(38.0 * zoom)).px(px(24.0 * zoom)).justify_between().child(left).child(right))
    }

    fn picker_row(
        id: String, label: String, selected: bool, theme: GraphiteTheme, cx: &mut Context<Self>,
        handler: impl Fn(&mut Self, &ClickEvent, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let (hover_bg, active_bg, accent) = (theme.row_hover.to_hsla(), theme.row_active.to_hsla(), theme.accent.to_hsla());
        h_stack(6.0)
            .id(SharedString::from(id)).h(px(26.)).px(px(8.)).rounded(px(5.)).cursor_pointer()
            .text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla())
            .when(selected, |r| r.bg(active_bg))
            .when(!selected, |r| r.hover(move |s| s.bg(hover_bg)))
            .child(div().w(px(12.)).flex().items_center().justify_center().when(selected, |s| s.child(Icon::new(IconName::Check).with_size(px(11.)).text_color(accent))))
            .child(div().flex_1().min_w_0().text_ellipsis().child(SharedString::from(label)))
            .on_click(cx.listener(handler))
            .into_any_element()
    }

    fn render_picker_popup(&self, theme: GraphiteTheme, cx: &mut Context<Self>) -> AnyElement {
        let (Some(picker), Some((x, y))) = (self.picker, self.picker_anchor) else { return div().into_any_element(); };
        let Some(slot) = self.picker_tab_id.as_deref()
            .and_then(|id| self.sessions.iter().find(|s| s.state.tab_id == id))
            .or_else(|| self.active_slot())
        else { return div().into_any_element(); };
        let state = &slot.state;
        let mut panel = v_stack(1.0)
            .id("chat-picker-popup").w(px(240.)).max_h(px(320.)).overflow_y_scroll().p(px(4.)).rounded(px(8.))
            .bg(theme.surface.to_hsla()).border_1().border_color(theme.rule_strong.to_hsla())
            .shadow(theme.shadow.to_box_shadows()).occlude().text_size(px(theme.type_scale.small))
            .on_mouse_down_out(cx.listener(|this, event: &gpui::MouseDownEvent, _w, cx| {
                if event.button == gpui::MouseButton::Left { this.dismissed_picker = this.picker.zip(this.picker_tab_id.clone()); }
                this.picker = None; this.picker_anchor = None; this.picker_tab_id = None;
                cx.notify();
            }));
        match picker {
            PickerMenu::Model => {
                if state.models.is_empty() { panel = panel.child(muted_text(theme, "No model catalog available yet.").px(px(8.)).py(px(6.))); }
                let current = state.model.clone().unwrap_or_default();
                for model in &state.models {
                    let selected = model.id == current && (model.id.is_empty() || state.provider.as_deref().is_none_or(|p| p == model.provider));
                    let (id, provider) = (model.id.clone(), model.provider.clone());
                    let label = if model.id.is_empty() { format!("{} (default)", model.name) } else { model.name.clone() };
                    panel = panel.child(Self::picker_row(format!("chat-model-{}-{}", model.provider, model.id), label, selected, theme, cx, move |this, _, _, cx| {
                        this.apply_model_choice(Some(provider.clone()), id.clone(), cx);
                    }));
                }
            }
            PickerMenu::Effort | PickerMenu::Thinking => {
                let (prefix, current, levels) = if picker == PickerMenu::Effort {
                    ("chat-effort", state.current_effort(), &state.effort_levels)
                } else {
                    ("chat-thinking", state.thinking_level.clone().unwrap_or_default(), &state.thinking_levels)
                };
                for level in levels {
                    let value = level.clone();
                    panel = panel.child(Self::picker_row(format!("{prefix}-{level}"), mt_gpui_chat::model::rpc::thinking_label(level), *level == current, theme, cx, move |this, _, _, cx| {
                        this.apply_effort_choice(value.clone(), cx);
                    }));
                }
            }
            PickerMenu::Permission => {
                for mode in state.permission_options() {
                    let label = match mode {
                        ChatPermission::Manual => "Manual", ChatPermission::AcceptEdits => "Accept edits",
                        ChatPermission::Auto => "Auto", ChatPermission::BypassPermissions => "Full access",
                        ChatPermission::Plan => "Plan", ChatPermission::DontAsk => "Don't ask",
                    };
                    panel = panel.child(Self::picker_row(format!("chat-permission-{}", mode.as_str()), label.into(), mode == state.permission, theme, cx, move |this, _, _, cx| {
                        this.apply_permission_choice(mode, cx);
                    }));
                }
            }
        }
        deferred(anchored().anchor(Anchor::BottomLeft).position(point(px(x as f32), px(y as f32))).offset(point(px(0.), px(-6.))).snap_to_window_with_margin(px(8.)).child(panel))
            .with_priority(1).into_any_element()
    }

    fn render_dialogs(&self, theme: GraphiteTheme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let mut column = div().flex().flex_col().flex_none();
        if let Some(pending) = &self.pending_rewind {
            let tab_id = pending.tab_id.clone();
            let mut row = h_stack(6.0);
            for (index, button) in pending.dialog.buttons().into_iter().enumerate() {
                let (tab, outcome) = (tab_id.clone(), button.outcome);
                let mut btn = Button::new(SharedString::from(format!("rewind-confirm-{index}"))).small().label(button.label);
                btn = if button.primary { btn.primary() } else { btn.ghost() };
                if button.danger { btn = btn.text_color(theme.danger.to_hsla()); }
                row = row.child(btn.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.resolve_rewind(&tab, outcome, cx))));
            }
            column = column.child(
                v_stack(4.0).px(px(10.)).py(px(6.)).flex_none().bg(theme.surface.to_hsla()).border_b_1().border_color(theme.warn.to_hsla()).text_size(px(theme.type_scale.small))
                    .child(h_stack(6.0)
                        .child(Icon::new(IconName::TriangleAlert).with_size(px(13.)).text_color(theme.warn.to_hsla()))
                        .child(div().min_w_0().font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child(pending.dialog.title.clone())))
                    .child(div().min_w_0().text_color(theme.fg_dim.to_hsla()).child(pending.dialog.note()))
                    .child(row),
            );
        }
        if let Some(dialog) = &self.continuation {
            let title = dialog.source.source_title.clone().unwrap_or_else(|| "this session".into());
            let mut panel = v_stack(4.0).px(px(10.)).py(px(6.)).flex_none().bg(theme.surface.to_hsla()).border_b_1().border_color(theme.accent.to_hsla()).text_size(px(theme.type_scale.small))
                .child(h_stack(6.0)
                    .child(Icon::new(IconName::CornerUpRight).with_size(px(13.)).text_color(theme.accent.to_hsla()))
                    .child(div().min_w_0().font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child("Continue in a new session…")))
                .child(div().min_w_0().text_color(theme.fg_dim.to_hsla()).child(SharedString::from(format!("Hand off {title} to a new agent session with a bounded transcript."))));
            let cancel_btn = || Button::new("continuation-cancel").small().ghost().label("Cancel").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(d) = this.continuation.as_mut() { d.cancel(); }
                this.continuation = None;
                cx.notify();
            }));
            if !dialog.open {
                panel = panel.child(div().text_color(theme.warn.to_hsla()).child("No context is available to continue this session.")).child(h_stack(6.0).child(cancel_btn()));
            } else {
                let mut agents = h_stack(6.0).child(div().text_color(theme.fg_dim.to_hsla()).child("Target agent:"));
                for agent in AgentKind::ALL {
                    let btn = Button::new(SharedString::from(format!("continuation-agent-{}", agent.command()))).small().label(agent.label());
                    let btn = if agent == self.continuation_target_agent { btn.primary() } else { btn.ghost() };
                    agents = agents.child(btn.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| { this.continuation_target_agent = agent; cx.notify(); })));
                }
                let mut modes = h_stack(6.0);
                for option in dialog.modes() {
                    let label = match option { ContinuationMode::Focused => "Focused", ContinuationMode::Full => "Full transcript" };
                    let btn = Button::new(SharedString::from(format!("continuation-mode-{}", option.as_str()))).small().label(label);
                    let btn = if option == dialog.mode { btn.primary() } else { btn.ghost() };
                    modes = modes.child(btn.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(d) = this.continuation.as_mut() { d.choose(option); }
                        cx.notify();
                    })));
                }
                panel = panel.child(agents).child(modes);
                if !dialog.can_offer_full() {
                    panel = panel.child(muted_text(theme, "Full transcript is unavailable without a transcript path.").text_size(px(theme.type_scale.micro)));
                }
                panel = panel.child(h_stack(6.0)
                    .child(Button::new("continuation-confirm").small().label("Continue").primary().on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.confirm_continuation(cx))))
                    .child(cancel_btn()));
            }
            column = column.child(panel);
        }
        if self.resume_picker.is_some() { column = column.child(super::resume::render_resume_picker(self, theme, window, cx)); }
        column.into_any_element()
    }

    pub(super) fn sync_queue_panel(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(slot) = self.sessions.get(index) else { return; };
        let status = slot.state.delivery_status();
        let actionable = status.open.iter().any(|a| matches!(a.state, AttemptState::Failed | AttemptState::Unconfirmed));
        let show = !slot.state.queue.is_empty() || status.pause.is_some() || !status.held.is_empty() || actionable;
        let sig = if show {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            for e in &slot.state.queue { e.text.hash(&mut h); }
            slot.state.queue_paused.hash(&mut h);
            slot.state.busy.hash(&mut h);
            self.queue_edit_index.hash(&mut h);
            format!("{status:?}").hash(&mut h);
            h.finish().max(1)
        } else { 0 };
        if slot.view.read(cx).queue_panel_sig() == sig { return; }
        let panel: Option<mt_gpui_chat::view::QueuePanelFactory> = show.then(|| {
            let (theme, paused, busy, edit_index) = (self.theme, slot.state.queue_paused, slot.state.busy, self.queue_edit_index);
            let entries: Vec<String> = slot.state.queue.iter().map(|e| e.text.clone()).collect();
            let (tab_id, weak) = (slot.state.tab_id.clone(), cx.weak_entity());
            std::rc::Rc::new(move || Self::render_queue_panel_element(theme, paused, busy, &entries, edit_index, status.clone(), tab_id.clone(), weak.clone())) as mt_gpui_chat::view::QueuePanelFactory
        });
        let view = slot.view.clone();
        view.update(cx, |view, cx| view.set_queue_panel(sig, panel, cx));
    }

    #[allow(clippy::too_many_arguments)]
    fn render_queue_panel_element(
        theme: GraphiteTheme, paused: bool, busy: bool, entries: &[String], edit_index: Option<usize>,
        status: crate::chat::engine::DeliveryStatus, tab_id: String, weak: gpui::WeakEntity<ChatWorkspace>,
    ) -> AnyElement {
        let mut bar = v_stack(4.0).mb(px(6.)).px(px(10.)).py(px(6.)).rounded(px(8.)).border_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla()).text_size(px(theme.type_scale.small));
        if let Some(pause) = &status.pause {
            let mut row = h_stack(6.0).child(div().flex_1().min_w_0().text_color(theme.warn.to_hsla()).child(SharedString::from(format!("Queue paused: {}", pause.note))));
            if !status.held.is_empty() {
                let (t1, t2, t3) = (tab_id.clone(), tab_id.clone(), tab_id.clone());
                row = row
                    .child(weak_btn("held-resume-all", "Resume", true, &weak, move |w, _, cx| w.resume_held_rows(&t1, cx)))
                    .child(weak_btn("held-send-one", "Send one", false, &weak, move |w, _, cx| w.send_one_held_row(&t2, cx)))
                    .child(weak_btn("held-new-message", "New message", false, &weak, move |w, _, cx| w.discard_held_rows(&t3, cx)));
            }
            bar = bar.child(row);
        }
        for row in &status.held {
            let (tab, id) = (tab_id.clone(), row.id.clone());
            bar = bar.child(h_stack(6.0)
                .child(div().flex_1().min_w_0().text_ellipsis().child(SharedString::from(format!("Held: {}", row.text))))
                .child(weak_btn(format!("held-drop-{}", row.id), "×", false, &weak, move |w, _, cx| w.drop_held_row(&tab, &id, cx))));
        }
        for attempt in status.open.iter().filter(|a| matches!(a.state, AttemptState::Failed | AttemptState::Unconfirmed)) {
            let failed = attempt.state == AttemptState::Failed;
            let (label, action) = if failed { ("Not sent", "Retry") } else { ("Unconfirmed", "Send again") };
            let note = if attempt.note.is_empty() { label.into() } else { format!("{label}: {}", attempt.note) };
            let (t1, id1, text1, t2, id2) = (tab_id.clone(), attempt.id.clone(), attempt.text.clone(), tab_id.clone(), attempt.id.clone());
            bar = bar.child(h_stack(6.0)
                .child(div().flex_1().min_w_0().text_ellipsis().child(SharedString::from(format!("{} — {note}", attempt.text))))
                .child(weak_btn(format!("attempt-retry-{}", attempt.id), action, true, &weak, move |w, _, cx| w.retry_delivery_attempt(&t1, &id1, &text1, cx)))
                .child(weak_btn(format!("attempt-dismiss-{}", attempt.id), "Dismiss", false, &weak, move |w, _, cx| w.dismiss_delivery_attempt(&t2, &id2, cx))));
        }
        if !entries.is_empty() {
            let summary = format!("Queue{} ({} waiting)", if paused { " paused" } else { "" }, entries.len());
            bar = bar.child(h_stack(6.0)
                .child(div().mr_auto().text_color(if paused { theme.warn } else { theme.fg_dim }.to_hsla()).child(summary))
                .child(weak_btn("queue-pause-toggle", if paused { "Resume" } else { "Pause" }, false, &weak, move |w, win, cx| {
                    w.queue_action(if paused { QueueAction::Resume } else { QueueAction::Pause }, win, cx);
                })));
        }
        for (index, entry_text) in entries.iter().enumerate() {
            let text = if edit_index == Some(index) { format!("Editing: {entry_text}") } else { entry_text.clone() };
            let mut row = h_stack(4.0).child(div().flex_1().min_w_0().text_ellipsis().text_color(theme.fg.to_hsla()).child(text));
            if busy { row = row.child(weak_btn(format!("queue-steer-{index}"), "Steer", false, &weak, move |w, _, cx| w.steer_queued_row(index, cx))); }
            for (suffix, label, act) in [
                ("send", "Send now", QueueAction::SendNow(index)), ("up", "↑", QueueAction::MoveUp(index)),
                ("down", "↓", QueueAction::MoveDown(index)), ("edit", "Edit", QueueAction::StartEdit(index)), ("cancel", "Cancel", QueueAction::Cancel(index)),
            ] {
                row = row.child(weak_btn(format!("queue-{suffix}-{index}"), label, false, &weak, move |w, win, cx| w.queue_action(act, win, cx)));
            }
            bar = bar.child(row);
        }
        bar.into_any_element()
    }

    fn render_panel(&self, panel: SidePanel, theme: GraphiteTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_stack(6.0).w(px(300.)).h_full().flex_none().p(px(10.)).bg(theme.surface.to_hsla()).border_l_1().border_color(theme.rule.to_hsla()).text_size(px(theme.type_scale.small));
        match panel {
            SidePanel::Queue => {
                let (paused, entries) = self.active_slot().map(|s| (s.state.queue_paused, s.state.queue.clone())).unwrap_or_default();
                body = body
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Message queue"))
                    .child(muted_text(theme, if paused { "Queue is paused; messages wait until resumed." } else { "Messages are sent in order after the running turn ends." }))
                    .child(Button::new("panel-queue-pause").small().label(if paused { "Resume queue" } else { "Pause queue" })
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.queue_action(if paused { QueueAction::Resume } else { QueueAction::Pause }, window, cx))));
                if entries.is_empty() { body = body.child(muted_text(theme, "No queued messages.")); }
                for (i, e) in entries.iter().enumerate() { body = body.child(div().text_color(theme.fg.to_hsla()).child(format!("{}. {}", i + 1, e.text))); }
            }
            SidePanel::Resources => {
                let Some(slot) = self.active_slot() else { return body; };
                let state = &slot.state;
                body = body.child(h_stack(6.0).child(div().font_weight(FontWeight::SEMIBOLD).child("Pi resources"))
                    .child(Button::new("resources-refresh").small().label("Check again").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_resources(cx)))));
                if state.agent != AgentKind::Pi {
                    body = body.child(muted_text(theme, "Pi resources are available for Pi sessions only."));
                } else {
                    let groups = state.resource_groups();
                    if groups.is_empty() && state.resources.is_none() {
                        body = body.child(muted_text(theme, "Check again to load pi's loaded extensions, skills and prompts."));
                    }
                    for g in groups {
                        body = body.child(muted_text(theme, g.title).font_weight(FontWeight::SEMIBOLD).text_size(px(theme.type_scale.micro)));
                        for name in g.names { body = body.child(div().text_color(theme.fg.to_hsla()).child(SharedString::from(name))); }
                    }
                    body = body.child(h_stack(6.0).child(div().font_weight(FontWeight::SEMIBOLD).child("Pi updates"))
                        .child(Button::new("updates-refresh").small().label("Check updates").on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_updates(cx)))));
                    for (idx, update) in state.update_cards().into_iter().enumerate() {
                        let mut card = v_stack(2.0).p(px(6.)).rounded(px(theme.metrics.radius)).border_1().border_color(theme.rule.to_hsla())
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child(update.title))
                            .child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg_dim.to_hsla()).child(SharedString::from(format!("{} {}", update.before, update.command))));
                        if !update.items.is_empty() {
                            card = card.child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg.to_hsla()).child(SharedString::from(update.items.join(", "))));
                        }
                        if !update.link.is_empty() {
                            let url = update.link;
                            card = card.child(Button::new(SharedString::from(format!("pi-update-link-{idx}"))).xsmall().ghost().label("Changelog")
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.emit(ChatWorkspaceEvent::OpenLink(url.clone())))));
                        }
                        body = body.child(card);
                    }
                }
            }
            SidePanel::Side => {
                if let Some(index) = self.active_side_slot_index() {
                    body = body
                        .child(h_stack(6.0).justify_between()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(format!("Side {}", self.sessions[index].state.side_ordinal))))
                            .child(Button::new("side-panel-close").small().ghost().label("Close").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if let Some(tab_id) = this.sessions.get(index).map(|s| s.state.tab_id.clone()) { this.close_session_by_id(&tab_id, cx); }
                            }))))
                        .child(div().flex_1().min_h_0().min_w_0().w_full().child(self.sessions[index].view.clone()));
                } else {
                    body = body.child(muted_text(theme, "Use /btw or the Side chat button to open a side chat panel."));
                }
            }
        }
        body
    }
}
