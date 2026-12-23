//! GPUI renderers for [`super::OrchestrationUi`] built on `mt_gpui_ui`.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, FontWeight, Hsla, MouseButton, SharedString};
use mt_core::orchestration::{CircuitBreakerSnapshot, OrchRun, OrchTask, WorkerRecord};
use mt_gpui_theme::gpui_compat::{colored_icon, svg_icon, tooltip_builder, KitIconName};
use mt_gpui_theme::{GraphiteTheme, MONO_FONT_FAMILY};
use mt_gpui_ui::{
    h_stack, v_stack, Button, ButtonKind, Card, EmptyState, IconButton, PillBadge, SectionHead,
    StatTile, StatusDot, Tone,
};

use super::model::{
    build_banner_model, build_sidebar_group_model, build_summary_model, build_worker_card,
    circuit_breaker_for_session, now_ms, runs_for_session, tasks_for_session, workers_for_session,
    BannerMode, FeedbackKind, OrchBannerModel, OrchestrationSession, SidebarWorkerGroupModel,
    SidebarWorkerRowModel, SummaryModel, WorkerCardModel,
};
use crate::chat::AgentKind;
use super::{OrchestrationUi, OrchestrationUiAction};

fn kind_tone(kind: &str) -> Tone {
    match kind {
        "running" | "ready" | "active" | "waiting_gate" | "gate" | "approval" => Tone::Accent,
        "completed" => Tone::Ok,
        "failed" | "blocked" | "danger" => Tone::Danger,
        "interrupted" | "waiting_answer" | "waiting" | "stalled" => Tone::Warn,
        _ => Tone::Neutral,
    }
}

fn dot(theme: &GraphiteTheme, state: &str) -> AnyElement {
    match state {
        "approval" => div()
            .size(px(6.)).flex_none().rounded_full().bg(theme.done.to_hsla())
            .border_2().border_color(theme.done.with_alpha(0.32).to_hsla())
            .into_any_element(),
        "interrupted" => div()
            .size(px(6.)).flex_none().rounded_full()
            .border_1().border_color(theme.warn.to_hsla())
            .into_any_element(),
        _ => StatusDot::tone(theme, kind_tone(state)).size(6.0).into_any_element(),
    }
}

fn pill(theme: &GraphiteTheme, label: impl Into<SharedString>, kind: &str) -> AnyElement {
    if kind == "approval" {
        return div()
            .flex_none().px(px(6.)).py(px(1.)).rounded_full()
            .bg(theme.done.with_alpha(0.18).to_hsla()).text_color(theme.done.to_hsla())
            .text_size(px(theme.type_scale.micro)).font_weight(FontWeight::SEMIBOLD)
            .child(label.into())
            .into_any_element();
    }
    if kind == "worktree" {
        return div().font_family(MONO_FONT_FAMILY).child(PillBadge::new(*theme, label, Tone::Neutral)).into_any_element();
    }
    PillBadge::new(*theme, label, kind_tone(kind)).into_any_element()
}

fn action_button(
    theme: &GraphiteTheme,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    disabled: bool,
    action: OrchestrationUiAction,
    cx: &mut Context<OrchestrationUi>,
) -> AnyElement {
    Button::new(*theme, id.into(), label)
        .kind(kind)
        .sm()
        .disabled(disabled)
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.fire_action(action.clone(), cx);
        }))
        .into_any_element()
}

fn text_line(text: impl Into<SharedString>, color: Hsla, size: f32) -> AnyElement {
    div().text_color(color).text_size(px(size)).child(text.into()).into_any_element()
}

fn worktree_action_buttons(
    prefix: &str,
    card: &WorkerCardModel,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> Vec<AnyElement> {
    let id = &card.worker_id;
    let diff_id = id.clone();
    let mut btns = vec![Button::new(*theme, SharedString::from(format!("{prefix}-diff-{id}")), card.actions.diff_label.clone())
        .ghost()
        .sm()
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            let action = this.request_diff_toggle(&diff_id);
            this.emit_actions(action.into_iter().collect(), cx);
        }))
        .into_any_element()];

    if card.actions.can_merge {
        btns.push(action_button(
            theme,
            format!("{prefix}-merge-{id}"),
            card.actions.merge_label.clone(),
            ButtonKind::Primary,
            card.actions.merge_busy,
            OrchestrationUiAction::WorktreeMerge { worker_id: id.clone() },
            cx,
        ));
    }
    if card.actions.can_clean {
        let force = card.worker.worktree.as_ref().is_some_and(|wt| wt.merged);
        btns.push(action_button(
            theme,
            format!("{prefix}-clean-{id}"),
            card.actions.clean_label.clone(),
            ButtonKind::Danger,
            card.actions.clean_busy,
            OrchestrationUiAction::WorktreeClean { worker_id: id.clone(), force },
            cx,
        ));
    }
    if card.actions.can_open_path {
        if let Some(path) = card.worker.worktree.as_ref().map(|wt| wt.path.clone()) {
            btns.push(action_button(
                theme,
                format!("{prefix}-open-path-{id}"),
                "Open Path",
                ButtonKind::Ghost,
                false,
                OrchestrationUiAction::OpenWorktreePath { worker_id: id.clone(), path },
                cx,
            ));
        }
    }
    btns
}

// ---------------------------------------------------------------------------
// Sidebar group
// ---------------------------------------------------------------------------

pub(super) fn render_sidebar_group(
    ui: &OrchestrationUi,
    session: &OrchestrationSession,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> Option<AnyElement> {
    let workers: Vec<WorkerRecord> = ui.workers.values().cloned().collect();
    let runs: Vec<OrchRun> = ui.runs.values().cloned().collect();
    let tasks: Vec<OrchTask> = ui.tasks.values().cloned().collect();
    let breakers: Vec<CircuitBreakerSnapshot> = ui.breakers.values().cloned().collect();
    let model = build_sidebar_group_model(
        session,
        &workers,
        &runs,
        &tasks,
        &breakers,
        ui.active_worker_id(),
        ui.is_group_collapsed(&session.id),
    )?;
    Some(render_sidebar_group_model(&model, theme, cx))
}

pub(super) fn render_sidebar_group_model(
    model: &SidebarWorkerGroupModel,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> AnyElement {
    let sid = &model.session_id;
    let toggle_sid = sid.clone();
    let summary_sid = sid.clone();
    let close_sid = sid.clone();
    let close_ids: Vec<String> = model.rows.iter().map(|row| row.worker_id.clone()).collect();
    let stop_ids: Vec<String> = model.rows.iter().filter(|row| row.can_stop).map(|row| row.worker_id.clone()).collect();
    let close_btn = (!close_ids.is_empty()).then(|| IconButton::new(*theme, SharedString::from(format!("orch-close-group-{sid}")), colored_icon(KitIconName::X, 14., theme.fg_dim.to_hsla())).size(24.).tooltip("Close all workers")
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.fire_action(OrchestrationUiAction::CloseGroup { worker_ids: close_ids.clone(), session_id: close_sid.clone() }, cx);
        })));

    let head_left = h_stack(4.)
        .min_w_0()
        .child(
            Button::new(*theme, SharedString::from(format!("orch-group-toggle-{sid}")), if model.collapsed { ">" } else { "v" })
                .ghost()
                .xs()
                .tooltip(if model.collapsed { "Expand worker group" } else { "Collapse worker group" })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.request_toggle_group(&toggle_sid);
                    cx.notify();
                })),
        )
        .child(
            h_stack(5.)
                .id(SharedString::from(format!("orch-group-open-summary-{sid}")))
                .px(px(4.)).py(px(1.)).rounded(px(theme.metrics.radius)).cursor_pointer()
                .hover(|s| s.bg(theme.row_hover.to_hsla()))
                .tooltip(tooltip_builder("Open Workers Summary (metrics, Task DAG, Worktree Diff/Merge)"))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.fire_action(OrchestrationUiAction::OpenSummary { session_id: summary_sid.clone() }, cx);
                }))
                .child(
                    div()
                        .text_size(px(theme.type_scale.micro)).font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.fg_faint.to_hsla())
                        .child(model.header_label.clone()),
                )
                .when_some(model.group_badge.as_ref(), |el, badge| el.child(pill(theme, badge.label.clone(), badge.kind))),
        );

    let head = h_stack(6.)
        .justify_between().min_h(px(20.)).px(px(4.))
        .child(head_left)
        .when(model.counts.active > 0, |el| el.child(
            Button::new(*theme, SharedString::from(format!("orch-stop-all-{sid}")), "Stop All")
                .ghost().xs().tooltip("Stop all active workers for this session")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    let actions = stop_ids.iter().cloned().map(|worker_id| OrchestrationUiAction::StopWorker { worker_id }).collect();
                    this.emit_actions(actions, cx);
                })),
        ))
        .children(close_btn);

    let c = model.counts;
    let counts_row = div()
        .px(px(4.)).pb(px(2.)).text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla())
        .child(format!("{} working · {} approval · {} ask · {} stalled", c.working, c.approval, c.ask, c.stalled));

    v_stack(1.)
        .ml(px(24.)).mr(px(7.)).mb(px(4.)).pl(px(12.))
        .border_l_1().border_color(theme.rule.to_hsla())
        .child(head)
        .child(counts_row)
        .when(!model.collapsed, |el| el.children(model.rows.iter().map(|row| render_sidebar_row(row, theme, cx))))
        .into_any_element()
}

fn render_sidebar_row(
    row: &SidebarWorkerRowModel,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> AnyElement {
    let worker_id = row.worker_id.clone();
    let stop_id = row.worker_id.clone();
    let agent = AgentKind::from_command(&row.agent);
    let mut el = h_stack(6.)
        .id(SharedString::from(format!("orch-sidebar-worker-{}", row.worker_id)))
        .h(px(24.)).px(px(5.)).rounded(px(theme.metrics.radius)).cursor_pointer()
        .text_color(if row.is_active_row { theme.fg.to_hsla() } else { theme.fg_dim.to_hsla() })
        .when(row.is_active_row, |el| el.bg(theme.session_active.to_hsla()))
        .when(!row.is_active_row, |el| el.hover(|s| s.bg(theme.row_hover.to_hsla())))
        .when(row.needs_approval && !row.is_active_row, |el| el.bg(theme.done.with_alpha(0.12).to_hsla()))
        .tooltip(tooltip_builder(row.tooltip.clone()))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.fire_action(OrchestrationUiAction::OpenWorker { worker_id: worker_id.clone() }, cx);
        }))
        .child(dot(theme, &row.dot_state))
        .when_some(agent, |el, agent| el.child(svg_icon(agent.icon(), 12., agent.icon_color(theme).to_hsla())))
        .child(div().flex_1().min_w_0().text_size(px(theme.type_scale.base_sm)).text_ellipsis().child(row.title.clone()));

    if let Some(badge) = &row.badge {
        el = el.child(
            div()
                .id(SharedString::from(format!("orch-sidebar-badge-{}", row.worker_id)))
                .tooltip(tooltip_builder(badge.tooltip.clone()))
                .child(pill(theme, badge.label, badge.kind)),
        );
    }
    if row.can_stop {
        el = el.child(
            Button::new(*theme, SharedString::from(format!("orch-sidebar-stop-{stop_id}")), "■")
                .ghost()
                .xs()
                .tooltip(row.stop_tooltip.clone())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.fire_action(OrchestrationUiAction::StopWorker { worker_id: stop_id.clone() }, cx);
                })),
        );
    }
    el.into_any_element()
}

// ---------------------------------------------------------------------------
// Banner
// ---------------------------------------------------------------------------

pub(super) fn render_banner(
    ui: &OrchestrationUi,
    session: &OrchestrationSession,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> Option<AnyElement> {
    let workers: Vec<WorkerRecord> = ui.workers.values().cloned().collect();
    let tasks: Vec<OrchTask> = ui.tasks.values().cloned().collect();
    let notices = ui.notices();
    let breakers: Vec<CircuitBreakerSnapshot> = ui.breakers.values().cloned().collect();
    let model = build_banner_model(session, &workers, &tasks, &notices, &breakers, ui.overlay_open())?;
    Some(render_banner_model(theme, &model, cx))
}

fn render_banner_model(
    theme: &GraphiteTheme,
    model: &OrchBannerModel,
    cx: &mut Context<OrchestrationUi>,
) -> AnyElement {
    let primary_action = match model.mode {
        BannerMode::Breaker => OrchestrationUiAction::ResetCircuitBreaker {
            parent_session_id: model.parent_session_id.clone().unwrap_or_default(),
        },
        BannerMode::Gate => OrchestrationUiAction::OpenSummary { session_id: model.session_id.clone() },
        BannerMode::Notice => OrchestrationUiAction::SendResultToChat {
            parent_session_id: model.parent_session_id.clone().unwrap_or_default(),
            formatted_prompt: model.formatted_prompt.clone().unwrap_or_default(),
        },
        BannerMode::Approval => OrchestrationUiAction::OpenWorker {
            worker_id: model.worker_id.clone().unwrap_or_default(),
        },
    };
    let secondary_action = match model.mode {
        BannerMode::Breaker => Some(OrchestrationUiAction::OpenSummary { session_id: model.session_id.clone() }),
        BannerMode::Notice => Some(OrchestrationUiAction::DismissNotices {
            parent_session_id: model.parent_session_id.clone().unwrap_or_default(),
        }),
        BannerMode::Gate | BannerMode::Approval => None,
    };

    let mut actions = h_stack(6.).flex_none().child(action_button(
        theme,
        format!("orch-banner-primary-{}", model.session_id),
        model.primary_label,
        ButtonKind::Primary,
        false,
        primary_action,
        cx,
    ));
    if let (Some(label), Some(action)) = (model.secondary_label, secondary_action) {
        actions = actions.child(action_button(
            theme,
            format!("orch-banner-secondary-{}", model.session_id),
            label,
            ButtonKind::Ghost,
            false,
            action,
            cx,
        ));
    }

    h_stack(12.)
        .id(SharedString::from(format!("orch-banner-{}", model.session_id)))
        .absolute().top(px(theme.metrics.bar_h + 42.0)).left(px(16.)).right(px(16.))
        .justify_between().px(px(12.)).py(px(8.)).rounded(px(theme.metrics.radius_lg))
        .bg(theme.tab_active.to_hsla()).border_1().border_color(theme.rule.to_hsla()).occlude()
        .child(
            div()
                .id(SharedString::from(format!("orch-banner-text-{}", model.session_id)))
                .flex_1().min_w_0().text_size(px(theme.type_scale.base_md))
                .text_color(theme.fg.to_hsla()).text_ellipsis()
                .tooltip(tooltip_builder(model.tooltip.clone()))
                .child(model.text.clone()),
        )
        .child(actions)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Worker overlay + detail
// ---------------------------------------------------------------------------

pub(super) fn render_worker_overlay(
    ui: &OrchestrationUi,
    theme: &GraphiteTheme,
    body: Option<AnyElement>,
    cx: &mut Context<OrchestrationUi>,
) -> Option<AnyElement> {
    let worker_id = ui.active_worker_id()?.to_string();
    let worker = ui.worker(&worker_id)?.clone();
    let card = build_worker_card(&worker, &ui.worker_ui, now_ms());

    let back = Button::new(*theme, "orch-worker-overlay-back", "← Back")
        .ghost().sm().tooltip("Back to workspace (Esc)")
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            this.fire_action(OrchestrationUiAction::CloseWorker, cx);
        }));

    let header = h_stack(8.)
        .flex_none().h(px(theme.metrics.bar_h)).pl(px(10.)).pr(px(theme.metrics.caption_reserve))
        .border_b_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
        .child(back)
        .child(dot(theme, &card.dot_state))
        .child(
            div()
                .flex_none().text_size(px(theme.type_scale.base_lg)).font_weight(FontWeight::MEDIUM)
                .text_color(theme.fg.to_hsla()).text_ellipsis()
                .child(worker.title.clone()),
        )
        .child(
            div()
                .flex_1().min_w_0().text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla())
                .text_ellipsis().child(super::model::worker_overlay_meta(&worker)),
        )
        .when(card.active, |el| {
            el.child(action_button(
                theme,
                "orch-worker-overlay-stop",
                "Stop",
                ButtonKind::Danger,
                false,
                OrchestrationUiAction::StopWorker { worker_id: worker_id.clone() },
                cx,
            ))
        });

    let stage = match body {
        Some(body) => div().flex_1().min_h_0().flex().child(body).into_any_element(),
        None => div()
            .id("orch-worker-detail-scroll")
            .flex_1().min_h_0().overflow_y_scroll().p(px(16.))
            .child(render_worker_detail_body(&card, theme, cx))
            .into_any_element(),
    };

    Some(
        div()
            .id("orch-worker-overlay")
            .absolute().top(px(0.)).left(px(0.)).size_full().occlude()
            .flex().flex_col().bg(theme.canvas.to_hsla())
            .child(header)
            .child(stage)
            .into_any_element(),
    )
}

pub(super) fn render_worker_detail_for(
    ui: &OrchestrationUi,
    worker_id: &str,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> Option<AnyElement> {
    let worker = ui.worker(worker_id)?.clone();
    let card = build_worker_card(&worker, &ui.worker_ui, now_ms());
    Some(
        v_stack(10.)
            .id(SharedString::from(format!("orch-worker-detail-{worker_id}")))
            .child(render_worker_detail_body(&card, theme, cx))
            .into_any_element(),
    )
}

fn render_worker_detail_body(
    card: &WorkerCardModel,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> AnyElement {
    let worker = &card.worker;
    let id = &card.worker_id;

    let mut head = h_stack(7.)
        .flex_wrap()
        .child(dot(theme, &card.dot_state))
        .child(
            div()
                .text_size(px(theme.type_scale.base_lg)).font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.fg.to_hsla()).child(worker.title.clone()),
        )
        .child(pill(theme, card.status_label.clone(), &card.dot_state))
        .when_some(card.worktree_pill.clone(), |el, label| el.child(pill(theme, label, "worktree")));
    if card.actions.can_stop {
        head = head.child(action_button(
            theme,
            format!("orch-detail-stop-{id}"),
            "Stop",
            ButtonKind::Danger,
            false,
            OrchestrationUiAction::StopWorker { worker_id: id.clone() },
            cx,
        ));
    } else if card.actions.can_resume {
        head = head.child(action_button(
            theme,
            format!("orch-detail-resume-{id}"),
            card.actions.resume_label.clone(),
            ButtonKind::Primary,
            card.actions.resume_busy,
            OrchestrationUiAction::ResumeWorker { worker_id: id.clone() },
            cx,
        ));
    }

    let model_text = card.model_label.as_deref().unwrap_or("(default model)");
    let usage_text = if card.usage_summary.is_empty() { "no token usage" } else { &card.usage_summary };
    let meta = v_stack(2.).children([
        format!("Client: {} · Model: {} · Permission: {}", card.client, model_text, worker.permission),
        format!("Duration: {} · Tokens: {} · Cost: {}", super::model::format_duration_ms(card.elapsed_ms), usage_text, card.cost_text),
        format!("Task: {} · Run: {} · Worker: {} · Session: {}", worker.task_id.as_deref().unwrap_or("—"), worker.run_id.as_deref().unwrap_or("—"), worker.id, worker.session_id),
        format!("CWD: {}", worker.cwd),
    ].into_iter().map(|line| text_line(line, theme.fg_faint.to_hsla(), theme.type_scale.small)));

    let mut sections = v_stack(10.)
        .child(head)
        .child(meta)
        .child(
            v_stack(3.)
                .child(SectionHead::new(*theme, "Task"))
                .child(text_line(worker.task.clone(), theme.fg_dim.to_hsla(), theme.type_scale.base_sm)),
        );

    if let Some(q) = &worker.pending_question {
        sections = sections.child(
            v_stack(3.)
                .p(px(8.)).rounded(px(theme.metrics.radius))
                .border_1().border_color(theme.warn.with_alpha(0.45).to_hsla()).bg(theme.warn.with_alpha(0.10).to_hsla())
                .child(SectionHead::new(*theme, "Question for coordinator"))
                .child(text_line(q.question.clone(), theme.fg.to_hsla(), theme.type_scale.base_sm))
                .children(q.options.iter().map(|o| text_line(format!("• {o}"), theme.fg_dim.to_hsla(), theme.type_scale.small))),
        );
    }

    sections = sections.child(
        v_stack(3.)
            .child(SectionHead::new(*theme, "Summary"))
            .child(match card.detail_text.as_ref() {
                Some(text) => text_line(
                    text.clone(),
                    if card.detail_is_error { theme.danger.to_hsla() } else { theme.fg_dim.to_hsla() },
                    theme.type_scale.base_sm,
                ),
                None => text_line("No worker summary yet.", theme.fg_faint.to_hsla(), theme.type_scale.small),
            }),
    );

    if !worker.artifacts.is_empty() {
        sections = sections.child(
            v_stack(2.)
                .child(SectionHead::new(*theme, "Artifacts"))
                .children(worker.artifacts.iter().map(|a| text_line(a.clone(), theme.fg_dim.to_hsla(), theme.type_scale.small))),
        );
    }

    if let Some(wt) = &worker.worktree {
        sections = sections.child(
            v_stack(4.)
                .child(SectionHead::new(*theme, "Worktree"))
                .child(text_line(
                    format!("Branch: {} · Base: {} · Merged: {} · Cleaned: {}", wt.branch, wt.base_branch.as_deref().unwrap_or("—"), wt.merged, wt.cleaned),
                    theme.fg_dim.to_hsla(),
                    theme.type_scale.small,
                ))
                .child(text_line(format!("Path: {} · Repo: {}", wt.path, wt.repo_root), theme.fg_faint.to_hsla(), theme.type_scale.small))
                .when(card.actions.has_worktree_actions, |el| {
                    el.child(h_stack(6.).flex_wrap().children(worktree_action_buttons("orch-detail", card, theme, cx)))
                }),
        );
    }

    sections
        .child(render_feedback(card, theme, cx))
        .child(render_diff_drawer(card, theme, cx))
        .into_any_element()
}

fn render_feedback(card: &WorkerCardModel, theme: &GraphiteTheme, cx: &mut Context<OrchestrationUi>) -> AnyElement {
    let Some(fb) = &card.feedback else {
        return div().into_any_element();
    };
    let (border, bg) = match fb.kind {
        FeedbackKind::Info => (theme.rule, theme.surface),
        FeedbackKind::Ok => (theme.ok.with_alpha(0.45), theme.ok.with_alpha(0.10)),
        FeedbackKind::Warn => (theme.warn.with_alpha(0.45), theme.warn.with_alpha(0.10)),
        FeedbackKind::Error => (theme.danger.with_alpha(0.45), theme.danger.with_alpha(0.10)),
    };
    v_stack(5.)
        .p(px(8.)).rounded(px(theme.metrics.radius))
        .border_1().border_color(border.to_hsla()).bg(bg.to_hsla())
        .text_size(px(theme.type_scale.base_sm))
        .child(
            h_stack(10.).justify_between().flex_wrap()
                .child(div().flex_1().min_w_0().text_color(theme.fg.to_hsla()).child(fb.text.clone()))
                .when(fb.needs_force_clean, |el| {
                    el.child(action_button(
                        theme,
                        format!("orch-force-clean-{}", card.worker_id),
                        "Confirm discard & clean",
                        ButtonKind::Danger,
                        false,
                        OrchestrationUiAction::WorktreeClean { worker_id: card.worker_id.clone(), force: true },
                        cx,
                    ))
                }),
        )
        .when(!fb.conflicts.is_empty(), |el| {
            el.child(
                div()
                    .font_family(MONO_FONT_FAMILY).text_size(px(theme.type_scale.small))
                    .text_color(theme.fg_dim.to_hsla())
                    .child(format!("Conflicts: {}", fb.conflicts.join(", "))),
            )
        })
        .into_any_element()
}

fn render_diff_drawer(card: &WorkerCardModel, theme: &GraphiteTheme, cx: &mut Context<OrchestrationUi>) -> AnyElement {
    let Some(drawer) = &card.diff else {
        return div().into_any_element();
    };
    let mut container = div()
        .flex().flex_col().rounded(px(theme.metrics.radius))
        .border_1().border_color(theme.rule.to_hsla()).bg(theme.canvas.to_hsla());
    match &drawer.snapshot {
        None => {
            container = container.child(
                div().p(px(8.)).text_size(px(theme.type_scale.small)).text_color(theme.fg_faint.to_hsla()).child("Loading diff…"),
            );
        }
        Some(_) => {
            let wid = card.worker_id.clone();
            container = container.child(
                h_stack(8.)
                    .justify_between().px(px(10.)).py(px(6.))
                    .border_b_1().border_color(theme.rule.to_hsla())
                    .text_size(px(theme.type_scale.small)).text_color(theme.fg_dim.to_hsla())
                    .child(drawer.stat_text.clone())
                    .child(action_button(
                        theme,
                        format!("orch-diff-refresh-{wid}"),
                        "Refresh",
                        ButtonKind::Ghost,
                        false,
                        OrchestrationUiAction::WorktreeDiff { worker_id: wid },
                        cx,
                    )),
            );
            if !drawer.files.is_empty() {
                container = container.child(
                    h_stack(5.)
                        .flex_wrap().px(px(10.)).py(px(7.))
                        .border_b_1().border_color(theme.rule.to_hsla())
                        .children(drawer.files.iter().map(|f| div().font_family(MONO_FONT_FAMILY).child(PillBadge::new(*theme, f.clone(), Tone::Neutral)))),
                );
            }
            container = container.child(
                div()
                    .id(SharedString::from(format!("orch-diff-code-{}", card.worker_id)))
                    .max_h(px(300.)).overflow_y_scroll().p(px(10.))
                    .font_family(MONO_FONT_FAMILY).text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla())
                    .child(drawer.code.clone()),
            );
        }
    }
    container.into_any_element()
}

// ---------------------------------------------------------------------------
// Workers Summary overlay
// ---------------------------------------------------------------------------

pub(super) fn render_summary_overlay(
    ui: &OrchestrationUi,
    session: &OrchestrationSession,
    session_label: &str,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> Option<AnyElement> {
    if ui.summary_session_id() != Some(session.id.as_str()) || ui.active_worker_id().is_some() {
        return None;
    }
    let all_workers: Vec<WorkerRecord> = ui.workers.values().cloned().collect();
    let all_runs: Vec<OrchRun> = ui.runs.values().cloned().collect();
    let all_tasks: Vec<OrchTask> = ui.tasks.values().cloned().collect();
    let breakers: Vec<CircuitBreakerSnapshot> = ui.breakers.values().cloned().collect();
    let model = build_summary_model(
        session_label,
        &workers_for_session(&all_workers, session),
        &runs_for_session(&all_runs, session),
        &tasks_for_session(&all_tasks, session),
        circuit_breaker_for_session(&breakers, session),
        &ui.worker_ui,
        now_ms(),
    );
    Some(render_summary_model(session, &model, theme, cx))
}

fn render_summary_model(
    session: &OrchestrationSession,
    model: &SummaryModel,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> AnyElement {
    let stop_session = session.clone();
    let header = h_stack(10.)
        .flex_none().h(px(theme.metrics.bar_h)).pl(px(12.)).pr(px(theme.metrics.caption_reserve))
        .border_b_1().border_color(theme.rule.to_hsla()).bg(theme.surface.to_hsla())
        .child(
            Button::new(*theme, "orch-summary-back", "← Back")
                .ghost().sm().tooltip("Back to workspace (Esc)")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.fire_action(OrchestrationUiAction::CloseSummary, cx);
                })),
        )
        .child(
            h_stack(10.).flex_1().min_w_0()
                .child(
                    div()
                        .flex_none().text_size(px(theme.type_scale.base_lg)).font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.fg.to_hsla()).text_ellipsis().child(model.title.clone()),
                )
                .child(
                    div()
                        .flex_1().min_w_0().text_size(px(theme.type_scale.small))
                        .text_color(theme.fg_faint.to_hsla()).text_ellipsis().child(model.header_meta.clone()),
                ),
        )
        .when(model.show_stop_all, |el| {
            el.child(
                Button::new(*theme, "orch-summary-stop-all", "Stop All")
                    .danger().sm()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        let actions = this.request_stop_all(&stop_session);
                        this.emit_actions(actions, cx);
                    })),
            )
        });

    let mut body = v_stack(16.).id("orch-summary-body").flex_1().min_h_0().overflow_y_scroll().p(px(20.));

    if let (Some(breaker), Some(message)) = (&model.breaker, &model.breaker_message) {
        body = body.child(
            h_stack(12.)
                .justify_between().p(px(10.)).rounded(px(theme.metrics.radius_lg))
                .border_1().border_color(theme.danger.with_alpha(0.45).to_hsla()).bg(theme.danger.with_alpha(0.10).to_hsla())
                .child(div().flex_1().min_w_0().text_size(px(theme.type_scale.base_md)).text_color(theme.fg.to_hsla()).child(message.clone()))
                .child(action_button(
                    theme,
                    "orch-summary-reset-breaker",
                    "Reset Breaker",
                    ButtonKind::Primary,
                    false,
                    OrchestrationUiAction::ResetCircuitBreaker { parent_session_id: breaker.parent_session_id.clone() },
                    cx,
                )),
        );
    }

    body = body.child(
        h_stack(10.).flex_wrap().children(
            model.metrics.iter().map(|c| StatTile::new(*theme, c.label.clone(), c.value.clone()).sublabel(c.sub.clone())),
        ),
    );

    if let Some(dag) = &model.dag {
        body = body.child(
            v_stack(8.)
                .child(SectionHead::new(*theme, dag.heading.clone()))
                .children(dag.groups.iter().map(|group| {
                    Card::new(*theme)
                        .gap(8.0)
                        .child(
                            h_stack(10.).justify_between().flex_wrap()
                                .child(div().text_size(px(theme.type_scale.base_lg)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child(group.title.clone()))
                                .child(pill(theme, group.pill.clone(), &group.status_key)),
                        )
                        .child(v_stack(8.).children(group.tasks.iter().map(|task| {
                            let waiting = task.status_key == "waiting_gate";
                            let mut actions = h_stack(6.).flex_wrap();
                            if task.can_open_worker {
                                if let Some(wid) = &task.worker_id {
                                    actions = actions.child(action_button(
                                        theme,
                                        format!("orch-dag-open-{}-{wid}", task.task_id),
                                        "Open Worker",
                                        ButtonKind::Ghost,
                                        false,
                                        OrchestrationUiAction::OpenWorker { worker_id: wid.clone() },
                                        cx,
                                    ));
                                }
                            }
                            if task.can_decide_gate {
                                actions = actions
                                    .child(action_button(
                                        theme,
                                        format!("orch-gate-approve-{}", task.task_id),
                                        "Approve",
                                        ButtonKind::Primary,
                                        false,
                                        OrchestrationUiAction::DecideGate { task_id: task.task_id.clone(), approved: true, note: None },
                                        cx,
                                    ))
                                    .child(action_button(
                                        theme,
                                        format!("orch-gate-reject-{}", task.task_id),
                                        "Reject",
                                        ButtonKind::Danger,
                                        false,
                                        OrchestrationUiAction::DecideGate { task_id: task.task_id.clone(), approved: false, note: None },
                                        cx,
                                    ));
                            }
                            h_stack(10.)
                                .justify_between().p(px(8.)).rounded(px(theme.metrics.radius)).border_1()
                                .border_color(if waiting { theme.accent.with_alpha(0.50).to_hsla() } else { theme.rule.to_hsla() })
                                .bg(if waiting { theme.accent.with_alpha(0.08).to_hsla() } else { theme.canvas.to_hsla() })
                                .child(
                                    v_stack(2.).flex_1().min_w_0()
                                        .child(
                                            h_stack(7.).flex_wrap()
                                                .child(dot(theme, &task.status_key))
                                                .child(div().text_size(px(theme.type_scale.base_md)).font_weight(FontWeight::MEDIUM).text_color(theme.fg.to_hsla()).child(task.title.clone()))
                                                .child(pill(theme, task.status_label.clone(), &task.status_key))
                                                .when(task.requires_gate, |el| el.child(pill(theme, "Gate", "gate"))),
                                        )
                                        .child(text_line(task.meta_text.clone(), theme.fg_faint.to_hsla(), theme.type_scale.small)),
                                )
                                .child(actions)
                        })))
                })),
        );
    }

    let workers_section = v_stack(8.)
        .child(SectionHead::new(*theme, model.workers_heading.clone()))
        .child(match &model.empty_message {
            Some(empty) => EmptyState::new(*theme, "No workers", empty.clone()).into_any_element(),
            None => v_stack(8.)
                .children(model.workers.iter().map(|card| render_summary_worker_card(card, theme, cx)))
                .into_any_element(),
        });
    body = body.child(workers_section);

    div()
        .id("orch-summary-overlay")
        .absolute().top(px(0.)).left(px(0.)).size_full().occlude()
        .flex().flex_col().bg(theme.canvas.to_hsla())
        .child(header)
        .child(body)
        .into_any_element()
}

fn render_summary_worker_card(
    card: &WorkerCardModel,
    theme: &GraphiteTheme,
    cx: &mut Context<OrchestrationUi>,
) -> AnyElement {
    let id = &card.worker_id;
    let title_row = h_stack(7.)
        .flex_wrap().min_w_0()
        .child(dot(theme, &card.dot_state))
        .child(div().text_size(px(theme.type_scale.base_lg)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child(card.worker.title.clone()))
        .child(pill(theme, card.status_label.clone(), &card.dot_state))
        .when_some(card.worktree_pill.clone(), |el, wt| el.child(pill(theme, wt, "worktree")));

    let mut actions = h_stack(6.).flex_wrap().child(action_button(
        theme,
        format!("orch-card-open-{id}"),
        "Open",
        ButtonKind::Ghost,
        false,
        OrchestrationUiAction::OpenWorker { worker_id: id.clone() },
        cx,
    ));
    if card.active {
        actions = actions.child(action_button(
            theme,
            format!("orch-card-stop-{id}"),
            "Stop",
            ButtonKind::Danger,
            false,
            OrchestrationUiAction::StopWorker { worker_id: id.clone() },
            cx,
        ));
    } else if card.actions.can_resume {
        actions = actions.child(action_button(
            theme,
            format!("orch-card-resume-{id}"),
            card.actions.resume_label.clone(),
            ButtonKind::Primary,
            card.actions.resume_busy,
            OrchestrationUiAction::ResumeWorker { worker_id: id.clone() },
            cx,
        ));
    }
    if card.actions.has_worktree_actions {
        actions = actions.children(worktree_action_buttons("orch-card", card, theme, cx));
    }

    Card::new(*theme)
        .gap(8.0)
        .child(
            div()
                .id(SharedString::from(format!("orch-worker-card-{id}")))
                .child(h_stack(10.).justify_between().flex_wrap().child(title_row).child(actions)),
        )
        .child(text_line(card.meta_line.clone(), theme.fg_faint.to_hsla(), theme.type_scale.small))
        .when_some(card.detail_text.as_ref(), |el, detail| {
            el.child(
                div()
                    .id(SharedString::from(format!("orch-card-detail-{id}")))
                    .max_h(px(110.)).overflow_y_scroll().text_size(px(theme.type_scale.base_md))
                    .text_color(if card.detail_is_error { theme.danger.to_hsla() } else { theme.fg_dim.to_hsla() })
                    .child(detail.clone()),
            )
        })
        .child(render_feedback(card, theme, cx))
        .child(render_diff_drawer(card, theme, cx))
        .into_any_element()
}
