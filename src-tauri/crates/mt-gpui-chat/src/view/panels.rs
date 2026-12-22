//! Auxiliary chat panels: standalone header, question rail, status banners,
//! background subagents strip, task dock and permission approval bar.

use gpui::prelude::*;
use gpui::{div, px, relative, AnyElement, ClickEvent, Context, ElementId, SharedString, Window};
use gpui_component::input::Textarea;
use gpui_component::{Icon, IconName, Sizable};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_ui::{h_stack, v_stack, Button, Callout, EllipsisLine, StatusDot, Tone};

use super::chrome::{heading_label, label, render_persona_avatar, row_icon_button, IconColors};
use super::question_rail::{self, RailMark};
use super::{ChatView, ChatViewEvent, TaskStatus};
use crate::model::approval::TuiPermissionPrompt;
use crate::model::task_dock::{format_task_duration, format_task_tokens};

impl ChatView {
    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (theme, zoom) = (self.theme, self.zoom);
        let (hover_bg, fg_dim, fg) = (theme.row_hover.to_hsla(), theme.fg_dim.to_hsla(), theme.fg.to_hsla());
        let dot_tone = if self.state.is_busy() { Tone::Accent } else { Tone::Neutral };
        let tasks = self.state.background_tasks().len();
        let max_w = self.chat_width.map(|w| w.min(1080.0)).unwrap_or(1080.0);

        let left: AnyElement = if let Some(persona) = &self.persona {
            h_stack(8.0 * zoom)
                .min_w_0()
                .child(render_persona_avatar(&theme, persona, 22.0 * zoom))
                .child(StatusDot::tone(&theme, dot_tone).size(7.0))
                .child(EllipsisLine::new(persona.name.clone(), theme.type_scale.base_sm, fg).semibold())
                .when(!persona.role.trim().is_empty(), |d| {
                    d.child(EllipsisLine::new(persona.role.clone(), theme.type_scale.micro, theme.fg_faint.to_hsla()))
                })
                .into_any_element()
        } else {
            let bot_badge = div()
                .size(px(20.0 * zoom)).rounded(px(6.)).bg(hover_bg)
                .flex().items_center().justify_center()
                .child(Icon::new(IconName::Bot).with_size(px(13.0 * zoom)).text_color(fg_dim));
            h_stack(7.0 * zoom)
                .min_w_0()
                .child(bot_badge)
                .child(StatusDot::tone(&theme, dot_tone).size(7.0))
                .child(heading_label(theme.type_scale.base_sm, fg, "Chat"))
                .into_any_element()
        };

        let wrap_on = self.state.code_wrap();
        let visual_src = self.state.show_visual_source();
        let right = h_stack(2.)
            .when(tasks > 0, |d| {
                let text = format!("{tasks} subagent{}", if tasks == 1 { "" } else { "s" });
                d.child(label(theme.type_scale.micro, theme.accent.to_hsla(), text).px(px(6.)))
            })
            .child(row_icon_button(
                "chat-find-open", Icon::new(IconName::Search), "Find in chat (Ctrl+F)",
                IconColors(fg_dim, fg, hover_bg), cx,
                |this, _, window, cx| this.open_find(window, cx),
            ))
            .child(row_icon_button(
                "chat-code-wrap", Icon::new(IconName::ALargeSmall),
                if wrap_on { "Code wrap: on" } else { "Code wrap: off" },
                IconColors(if wrap_on { theme.accent.to_hsla() } else { fg_dim }, fg, hover_bg), cx,
                |this, _, _, cx| { this.state.toggle_code_wrap(); cx.notify(); },
            ))
            .child(row_icon_button(
                "chat-visual-source",
                Icon::new(if visual_src { IconName::Eye } else { IconName::EyeOff }),
                if visual_src { "Showing HTML source" } else { "Show HTML source" },
                IconColors(if visual_src { theme.accent.to_hsla() } else { fg_dim }, fg, hover_bg), cx,
                |this, _, _, cx| { this.state.toggle_visual_source(); cx.notify(); },
            ));

        div()
            .flex_none().w_full().flex().flex_row().justify_center().bg(theme.canvas.to_hsla())
            .child(
                h_stack(8.)
                    .w_full().max_w(px(max_w)).h(px(38.0 * zoom)).px(px(24.0 * zoom))
                    .justify_between()
                    .child(left)
                    .child(right),
            )
    }

    pub(super) fn render_question_rail(
        &self,
        marks: &[RailMark],
        active_row: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if marks.is_empty() { return None; }
        let theme = self.theme;
        let mut rail = v_stack(2.)
            .absolute().top(px(0.)).left(px(1.)).bottom(px(0.)).w(px(30.))
            .items_center().justify_center();

        for mark in marks {
            let row = mark.row_index;
            let active = active_row == Some(row);
            let hovered = self.rail_hover == Some(row);
            let dot_size = if active || hovered { 10.0 } else { 6.0 };
            let dot_color = if active { theme.fg } else if hovered { theme.accent } else { theme.rule_strong };
            let mut item = div()
                .relative().size(px(14.)).flex().items_center().justify_center()
                .id(ElementId::Name(format!("chat-rail-mark-{row}").into()))
                .cursor_pointer()
                .on_hover(cx.listener(move |this, h: &bool, _, cx| {
                    let next = h.then_some(row);
                    if this.rail_hover != next { this.rail_hover = next; cx.notify(); }
                }))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.jump_to_question(row, cx)))
                .child(
                    div().size(px(dot_size)).rounded_full().bg(dot_color.to_hsla())
                        .opacity(if active { 1.0 } else { 0.55 }),
                );
            if hovered {
                item = item.child(
                    label(theme.type_scale.micro, theme.fg_dim.to_hsla(), mark.preview.clone())
                        .absolute().left(px(20.)).top(px(-2.)).w(px(230.)).p(px(6.))
                        .rounded(px(theme.metrics.radius))
                        .border_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
                        .line_height(relative(1.4)),
                );
            }
            rail = rail.child(item);
        }
        Some(rail.into_any_element())
    }

    pub(super) fn jump_to_question(&mut self, row: usize, cx: &mut Context<Self>) {
        self.state.set_pinned_to_bottom(false);
        self.rail_active = Some(row);
        self.rail_hover = None;
        self.selection.clear();
        self.state.set_selection_quote(None);
        self.timeline_scroll.jump_to_row(row);
        cx.notify();
    }

    pub(super) fn render_status_bars(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut column = v_stack(4.).flex_none();

        if self.state.following_terminal() {
            let weak = cx.entity().downgrade();
            column = column.child(
                Callout::new(theme, Tone::Accent, "Following terminal").action(
                    Button::new(theme, "chat-open-terminal", "Open terminal").ghost().sm().on_click(move |_, _, cx| {
                        if let Some(v) = weak.upgrade() { v.update(cx, |_, cx| cx.emit(ChatViewEvent::OpenTerminal)); }
                    }),
                ),
            );
        }
        if self.state.connection_closed() {
            let weak = cx.entity().downgrade();
            column = column.child(
                Callout::new(theme, Tone::Warn, "Chat connection closed; the transcript is still readable").action(
                    Button::new(theme, "chat-reopen-connection", "Reopen").primary().sm().on_click(move |_, _, cx| {
                        if let Some(v) = weak.upgrade() { v.update(cx, |_, cx| cx.emit(ChatViewEvent::Reopen)); }
                    }),
                ),
            );
        }
        if self.state.new_messages() > 0 || !self.state.is_pinned_to_bottom() {
            let count = self.state.new_messages();
            let text = if count > 0 { format!("Back to bottom ({count} new messages)") } else { "Back to bottom".to_string() };
            let weak = cx.entity().downgrade();
            column = column.child(
                div().flex().flex_row().justify_center().px(px(12.)).py(px(4.)).child(
                    Button::new(theme, "chat-back-to-bottom", text).sm().on_click(move |_, _, cx| {
                        if let Some(v) = weak.upgrade() {
                            v.update(cx, |this, cx| {
                                this.state.back_to_bottom();
                                this.rail_active = None;
                                this.timeline_scroll.follow_tail();
                                cx.notify();
                            });
                        }
                    }),
                ),
            );
        }
        let auto_jump = if self.state.jump_target().is_none() && !self.state.is_pinned_to_bottom() {
            let questions = question_rail::collect_display_questions(self.state.timeline(), self.state.display_rows());
            let model = question_rail::rail_model(&questions, self.timeline_height.get());
            question_rail::active_mark(&model.marks, &self.visible_range, false)
                .and_then(|active| question_rail::next_question(&model.marks, active))
        } else {
            None
        };
        if let Some(target) = self.state.jump_target().or(auto_jump) {
            let weak = cx.entity().downgrade();
            column = column.child(
                div().flex().flex_row().justify_center().px(px(12.)).py(px(4.)).child(
                    Button::new(theme, "chat-jump-question", "Jump to this question").ghost().sm().on_click(move |_, _, cx| {
                        if let Some(v) = weak.upgrade() {
                            v.update(cx, |this, cx| {
                                this.state.set_pinned_to_bottom(false);
                                this.rail_active = Some(target);
                                this.timeline_scroll.jump_to_row(target);
                                cx.notify();
                            });
                        }
                    }),
                ),
            );
        }
        column.into_any_element()
    }

    pub(super) fn render_background_strip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tasks = self.state.background_tasks();
        if tasks.is_empty() { return None; }
        let theme = self.theme;
        let mut list = h_stack(6.).flex_wrap();
        for task in tasks {
            let (open_id, weak) = (task.id.clone(), cx.entity().downgrade());
            list = list.child(
                Button::new(theme, SharedString::from(format!("subagent-bg-{}", task.id)), format!("{} · {}", task.description, task.kind))
                    .ghost().sm()
                    .on_click(move |_, _, cx| {
                        if let Some(v) = weak.upgrade() {
                            let id = open_id.clone();
                            v.update(cx, |this, cx| { this.open_background_subagent(&id, cx); });
                        }
                    }),
            );
            if self.subagent_stop_enabled {
                let (stop_id, weak) = (task.id.clone(), cx.entity().downgrade());
                list = list.child(
                    Button::new(theme, SharedString::from(format!("subagent-stop-{}", task.id)), "Stop")
                        .sm()
                        .on_click(move |_, _, cx| {
                            if let Some(v) = weak.upgrade() {
                                let id = stop_id.clone();
                                v.update(cx, |_, cx| cx.emit(ChatViewEvent::StopSubagent { id }));
                            }
                        }),
                );
            }
        }
        Some(
            v_stack(4.)
                .flex_none().px(px(12.)).py(px(6.))
                .border_t_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
                .child(heading_label(theme.type_scale.micro, theme.fg_faint.to_hsla(), format!("Background subagents ({})", tasks.len())))
                .child(list)
                .into_any_element(),
        )
    }

    pub(super) fn render_task_dock(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dock = self.state.task_dock()?.clone();
        let theme = self.theme;
        let open = self.state.task_dock_open();
        let (completed, total) = dock.progress();
        let faint = theme.fg_faint.to_hsla();

        let mut header = h_stack(6.)
            .id("chat-task-dock-header")
            .min_w_0().w_full().cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_task_dock(cx)))
            .child(label(theme.type_scale.micro, faint, if open { "▾" } else { "▸" }).flex_none())
            .child(heading_label(theme.type_scale.small, theme.fg.to_hsla(), dock.title()).flex_none());
        if total > 0 {
            header = header.child(label(theme.type_scale.micro, faint, format!("{completed}/{total}")).flex_none());
        }
        if let Some(goal) = &dock.goal {
            let status_color = if goal.is_complete() {
                theme.ok
            } else if matches!(goal.status.as_str(), "blocked" | "budget_limited") {
                theme.danger
            } else if goal.status == "paused" {
                theme.warn
            } else {
                theme.accent
            };
            header = header.child(label(theme.type_scale.micro, status_color.to_hsla(), goal.status_label()).flex_none());
            let mut usage = Vec::new();
            if let Some(tokens) = goal.tokens_used { usage.push(format!("{} tokens", format_task_tokens(tokens))); }
            if let Some(secs) = goal.active_seconds { usage.push(format_task_duration(secs)); }
            if !usage.is_empty() {
                header = header.child(label(theme.type_scale.micro, faint, usage.join(" · ")).flex_none());
            }
            if !goal.objective.is_empty() {
                header = header.child(div().flex_1().min_w_0().child(EllipsisLine::new(goal.objective.clone(), theme.type_scale.micro, faint)));
            }
        } else if let Some(running) = dock.running_task() {
            header = header.child(
                div().flex_1().min_w_0().child(EllipsisLine::new(running.display_label().to_string(), theme.type_scale.micro, theme.accent.to_hsla())),
            );
        }

        let mut panel = v_stack(4.)
            .flex_none().px(px(12.)).py(px(6.))
            .border_t_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
            .child(header);
        if open {
            let mut body = v_stack(3.).pt(px(2.));
            if dock.tasks.is_empty() {
                body = body.child(label(theme.type_scale.micro, faint, "No checklist steps yet."));
            }
            for task in &dock.tasks {
                let (mark_c, text_c) = match task.status {
                    TaskStatus::Completed => (theme.ok, theme.fg_faint),
                    TaskStatus::InProgress => (theme.accent, theme.fg),
                    TaskStatus::Skipped => (theme.fg_faint, theme.fg_faint),
                    TaskStatus::Pending => (theme.fg_faint, theme.fg),
                };
                body = body.child(
                    h_stack(6.).min_w_0()
                        .child(label(theme.type_scale.micro, mark_c.to_hsla(), task.check_mark()).flex_none().w(px(12.)))
                        .child(label(theme.type_scale.micro, text_c.to_hsla(), task.display_label().to_string()).flex_1().min_w_0())
                        .child(label(theme.type_scale.micro, faint, task.status_label()).flex_none()),
                );
            }
            panel = panel.child(body);
        }
        Some(panel.into_any_element())
    }

    pub(super) fn render_approval_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Some(prompt) = self.state.approval().cloned() else {
            clear_approval_input(self, window, cx);
            return None;
        };
        let theme = self.theme;
        sync_approval_prompt(self, &prompt, window, cx);

        let mut options = v_stack(4.);
        for option in &prompt.options {
            options = options.child(render_approval_option(
                option.index, option.label.clone(), option.index == prompt.selected, theme, cx,
            ));
        }
        let weak_s = cx.entity().downgrade();
        let weak_c = cx.entity().downgrade();
        let controls = div()
            .flex().flex_row().items_end().gap(px(6.))
            .child(div().flex_1().min_w_0().child(Textarea::new(&self.approval_input)))
            .child(
                Button::new(theme, "approval-custom-send", "Send custom").sm().on_click(move |_, window, cx| {
                    if let Some(v) = weak_s.upgrade() { v.update(cx, |this, cx| this.submit_approval_custom(window, cx)); }
                }),
            )
            .child(
                Button::new(theme, "approval-cancel", "Cancel").ghost().sm().on_click(move |_, _, cx| {
                    if let Some(v) = weak_c.upgrade() { v.update(cx, |this, cx| this.cancel_approval(cx)); }
                }),
            );

        Some(
            v_stack(6.)
                .flex_none().px(px(12.)).py(px(8.))
                .border_t_1().border_color(theme.warn.to_hsla()).bg(theme.surface.to_hsla())
                .child(heading_label(theme.type_scale.small, theme.warn.to_hsla(), "Permission required"))
                .child(options)
                .child(controls)
                .into_any_element(),
        )
    }
}

fn render_approval_option(
    index: usize,
    text: String,
    selected: bool,
    theme: GraphiteTheme,
    cx: &mut Context<ChatView>,
) -> AnyElement {
    let bg = if selected { theme.row_active } else { theme.canvas };
    let border = if selected { theme.accent } else { theme.rule };
    div()
        .id(SharedString::from(format!("approval-{index}")))
        .w_full().min_w_0().px(px(9.)).py(px(7.)).rounded(px(8.))
        .border_1().border_color(border.to_hsla()).bg(bg.to_hsla())
        .text_size(px(12.5)).line_height(relative(1.45)).text_color(theme.fg.to_hsla())
        .cursor_pointer()
        .hover(move |s| s.border_color(theme.rule_strong.to_hsla()).bg(theme.row_hover.to_hsla()))
        .child(div().w_full().min_w_0().whitespace_normal().child(text))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose_approval(index, cx)))
        .into_any_element()
}

/// Reset the custom-answer widget only when the prompt changes so typing never jumps the caret.
fn sync_approval_prompt(
    this: &mut ChatView,
    prompt: &TuiPermissionPrompt,
    window: &mut Window,
    cx: &mut Context<ChatView>,
) {
    let sig = format!("{prompt:?}");
    if this.approval_prompt_sig.as_deref() == Some(sig.as_str()) { return; }
    this.approval_prompt_sig = Some(sig);
    let text = this.state.approval_custom().to_string();
    if this.approval_input.read(cx).value() != text {
        this.approval_input.update(cx, |input, cx| input.set_value(text, window, cx));
    }
}

fn clear_approval_input(this: &mut ChatView, window: &mut Window, cx: &mut Context<ChatView>) {
    if this.approval_prompt_sig.take().is_some() && !this.approval_input.read(cx).value().is_empty() {
        this.approval_input.update(cx, |input, cx| input.set_value("", window, cx));
    }
}
