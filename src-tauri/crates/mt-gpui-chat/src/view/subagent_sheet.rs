//! Subagent detail bottom sheet rendered over the chat surface.

use gpui::prelude::*;
use gpui::{div, px, relative, AnyElement, Context, MouseButton, SharedString};
use mt_gpui_theme::MONO_FONT_FAMILY;
use mt_gpui_ui::{h_stack, v_stack, Button, EllipsisLine, PillBadge, StatusDot, Tone};

use super::chrome::{heading_label, label, subagent_tone};
use super::{ChatView, ChatViewEvent, SubagentDetail};

impl ChatView {
    pub(super) fn render_subagent_sheet(
        &self,
        detail: SubagentDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let tone = subagent_tone(detail.status);
        let status_color = mt_gpui_ui::tone_palette(&theme, tone).fg;
        let faint = theme.fg_faint.to_hsla();
        let tokens = detail.tokens.map(|n| format!(" · {n} tokens")).unwrap_or_default();
        let source = if detail.background { "background" } else { "transcript" };

        let weak_b = cx.entity().downgrade();
        let back = Button::new(theme, "subagent-sheet-back", "← Back to main agent")
            .ghost().sm()
            .on_click(move |_, _, cx| {
                if let Some(v) = weak_b.upgrade() { v.update(cx, |this, cx| this.close_subagent_sheet(cx)); }
            });
        let weak_c = cx.entity().downgrade();
        let close = Button::new(theme, "subagent-sheet-close", "×")
            .ghost().sm()
            .on_click(move |_, _, cx| {
                if let Some(v) = weak_c.upgrade() { v.update(cx, |this, cx| this.close_subagent_sheet(cx)); }
            });

        let head = h_stack(8.)
            .flex_none().px(px(12.)).py(px(9.))
            .border_b_1().border_color(theme.rule.to_hsla())
            .child(back)
            .child(StatusDot::tone(&theme, tone).size(7.0))
            .child(EllipsisLine::new(detail.label.clone(), theme.type_scale.base_sm, theme.fg.to_hsla()).semibold())
            .child(PillBadge::new(theme, source, Tone::Neutral))
            .child(
                div().flex_1().min_w_0().child(
                    EllipsisLine::new(format!("{}{tokens}", detail.status_label()), theme.type_scale.micro, status_color),
                ),
            )
            .child(close);

        let mut body = v_stack(14.)
            .id("chat-subagent-sheet-body")
            .flex_1().min_h_0().overflow_y_scroll()
            .px(px(14.)).pt(px(12.)).pb(px(16.))
            .child(
                v_stack(6.)
                    .child(heading_label(theme.type_scale.micro, faint, "PROMPT"))
                    .child(label(theme.type_scale.body, theme.fg.to_hsla(), detail.prompt.clone()).line_height(relative(1.45))),
            );

        if !detail.steps.is_empty() {
            let mut steps = v_stack(6.)
                .child(heading_label(theme.type_scale.micro, faint, format!("STEPS ({})", detail.steps.len())));
            for step in &detail.steps {
                let border = if step.is_error { theme.danger } else { theme.rule };
                let title_c = if step.is_error { theme.danger } else { theme.fg };
                let mut row = v_stack(4.)
                    .px(px(8.)).py(px(6.)).rounded(px(5.))
                    .border_1().border_color(border.to_hsla())
                    .child(
                        div()
                            .flex().flex_row().items_baseline().gap(px(7.))
                            .child(heading_label(theme.type_scale.small, title_c.to_hsla(), step.title.clone()))
                            .when(!step.detail.is_empty(), |r| {
                                r.child(
                                    EllipsisLine::new(step.detail.clone(), theme.type_scale.micro, faint)
                                        .into_any_element(),
                                )
                            }),
                    );
                if !step.output.is_empty() {
                    row = row.child(
                        label(theme.type_scale.micro, theme.fg_dim.to_hsla(), step.output.clone())
                            .px(px(8.)).py(px(6.)).rounded(px(4.)).bg(theme.canvas.to_hsla())
                            .font_family(SharedString::from(MONO_FONT_FAMILY)),
                    );
                }
                steps = steps.child(row);
            }
            body = body.child(steps);
        }

        let mut reply_col = v_stack(6.).child(heading_label(
            theme.type_scale.micro,
            faint,
            if detail.reply_is_error { "ERROR" } else { "REPLY" },
        ));
        if detail.reply.is_empty() {
            reply_col = reply_col.child(label(
                theme.type_scale.small,
                faint,
                if detail.is_running() { "Working…" } else { "(no reply yet)" },
            ));
        } else {
            let reply_c = if detail.reply_is_error { theme.danger } else { theme.fg }.to_hsla();
            reply_col = reply_col.child(
                label(theme.type_scale.body, reply_c, detail.reply.clone()).line_height(relative(1.45)),
            );
            if detail.reply_truncated {
                reply_col = reply_col.child(label(theme.type_scale.micro, faint, "Reply truncated at 20,000 characters."));
            }
        }
        body = body.child(reply_col);

        if detail.background && self.subagent_stop_enabled {
            if let Some(id) = detail.id.clone() {
                let weak_s = cx.entity().downgrade();
                body = body.child(
                    Button::new(theme, "subagent-sheet-stop", "Stop subagent").sm().on_click(move |_, _, cx| {
                        if let Some(v) = weak_s.upgrade() {
                            let id = id.clone();
                            v.update(cx, |_, cx| cx.emit(ChatViewEvent::StopSubagent { id }));
                        }
                    }),
                );
            }
        }

        let panel = div()
            .id("chat-subagent-sheet-panel")
            .w_full().max_w(px(760.)).min_h(px(320.)).max_h(relative(0.80))
            .flex().flex_col().rounded_t(px(5.))
            .bg(theme.surface.to_hsla())
            .border_1().border_b_0().border_color(theme.rule.to_hsla())
            .shadow_lg().text_color(theme.fg.to_hsla())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(head)
            .child(body);

        div()
            .id("chat-subagent-sheet")
            .absolute().inset_0().occlude()
            .flex().flex_row().items_end().justify_center().px(px(16.))
            .bg(theme.canvas.to_hsla().opacity(0.78))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_subagent_sheet(cx)))
            .child(panel)
            .into_any_element()
    }
}
