//! Items workspace renderer for [`BotsView`] built on `mt_gpui_ui`:
//! new-item form, filter toolbar, paginated status groups, item cards, and expanded detail panel.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, IntoElement, SharedString, Window};
use gpui_kit::assets::IconName;
use mt_gpui_ui::{
    h_stack, v_stack, Callout, Card, EmptyState, FormField, Hairline, InsetRow, PageBody,
    PageHeader, PillBadge, SectionHead, SegmentedControl, SegmentedOption, Tone,
};
use mt_plugin_bots::types::{AnswerDeliveryState, BotItem, BotItemLinkKind, BotItemPriority, BotItemStatus};

use crate::actions::BotsAction;
use crate::chrome::{btn, card_title_row, clamp_text, icon_px, meta_item, text_area, text_input};
use crate::events::BotsViewEvent;
use crate::forms::{BotWorker, SnoozePreset};
use crate::model::{
    format_relative_time, format_snooze_until_label, is_item_closed, item_priority_label,
    item_status_label, BotItemFilter,
};
use crate::view::{text_block, BotsView};

fn next_priority(p: BotItemPriority) -> BotItemPriority {
    match p {
        BotItemPriority::Low => BotItemPriority::Normal,
        BotItemPriority::Normal => BotItemPriority::High,
        BotItemPriority::High => BotItemPriority::Urgent,
        BotItemPriority::Urgent => BotItemPriority::Low,
    }
}

impl BotsView {
    fn answer_delivery_row(&self, item: &BotItem, with_actions: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(delivery) = item.answer_delivery.as_ref() else {
            return div().into_any_element();
        };
        let badge = match delivery.state {
            AnswerDeliveryState::Delivered => PillBadge::new(theme, "Delivered", Tone::Ok),
            AnswerDeliveryState::Queued => PillBadge::new(theme, "Queued", Tone::Neutral),
            AnswerDeliveryState::Failed => PillBadge::new(theme, "Delivery failed", Tone::Danger),
        };
        let mut row = h_stack(6.).flex_wrap().child(badge);
        if let Some(err) = delivery.error.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
            row = row.child(clamp_text(format!("Error: {err}"), theme.type_scale.micro, theme.fg_faint.to_hsla(), 1));
        }
        if with_actions && matches!(delivery.state, AnswerDeliveryState::Queued | AnswerDeliveryState::Failed) {
            let (v_retry, v_discard) = (cx.entity().clone(), cx.entity().clone());
            let (id_retry, id_discard) = (item.id.clone(), item.id.clone());
            row = row
                .child(btn(theme, SharedString::from(format!("item-answer-retry-{}", item.id)), "Retry").ghost().sm().on_click(move |_, _, cx| {
                    let iid = id_retry.clone();
                    v_retry.update(cx, |this, cx| match this.state.item_retry_answer_action(&iid) {
                        Ok(a) => this.dispatch(a, cx),
                        Err(e) => this.fail(e, cx),
                    });
                }))
                .child(btn(theme, SharedString::from(format!("item-answer-discard-{}", item.id)), "Discard").ghost().sm().on_click(move |_, _, cx| {
                    let iid = id_discard.clone();
                    v_discard.update(cx, |this, cx| match this.state.item_discard_answer_action(&iid) {
                        Ok(a) => this.dispatch(a, cx),
                        Err(e) => this.fail(e, cx),
                    });
                }));
        }
        row.into_any_element()
    }
    pub(crate) fn render_tasks_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.apply_e2e_pending_item(window, cx);
        self.sync_item_edit_selection(window, cx);
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else {
            return text_block("No bot selected.", theme.type_scale.small, theme.fg_faint.to_hsla());
        };
        let now = mt_plugin_bots::now_ms();
        let workers = self.state.workers_for_bot(&bot.id);

        // Filter segmented bar
        let v_flt = cx.entity().clone();
        let filter_row = SegmentedControl::new(
            theme,
            "item-filter",
            BotItemFilter::ALL.into_iter().map(|f| SegmentedOption::new(f, f.label())).collect(),
            self.state.item_filter,
        ).on_select(move |f, _, cx| v_flt.update(cx, |this, cx| { this.state.set_item_filter(f); cx.notify(); }));

        // New item card
        let (v_prio, v_add) = (cx.entity().clone(), cx.entity().clone());
        let new_item_card = Card::new(theme)
            .gap(14.)
            .child(SectionHead::new(theme, "New item").icon(icon_px(IconName::Plus, 14.)))
            .child(FormField::new(theme, "TITLE").child(text_input(theme, &self.inputs.item_title)))
            .child(FormField::new(theme, "DESCRIPTION").child(text_area(theme, &self.inputs.item_desc)))
            .child(FormField::new(theme, "ATTACHMENTS (OPTIONAL)").child(text_area(theme, &self.inputs.item_attachments)))
            .child(Hairline::new(theme))
            .child(
                h_stack(8.).flex_wrap().justify_between()
                    .child(
                        btn(theme, "new-item-priority", format!("Priority: {}", item_priority_label(self.new_item_priority)))
                            .secondary().sm()
                            .on_click(move |_, _, cx| v_prio.update(cx, |this, cx| { this.new_item_priority = next_priority(this.new_item_priority); cx.notify(); })),
                    )
                    .child(
                        btn(theme, "new-item-add", "Add item").primary().sm().on_click(move |_, w, cx| {
                            v_add.update(cx, |this, cx| {
                                let title = this.inputs.item_title.read(cx).value().to_string();
                                let desc = this.inputs.item_desc.read(cx).value().to_string();
                                let att = this.inputs.item_attachments.read(cx).value().to_string();
                                match this.state.item_create_action_with_attachments(&title, &desc, Some(this.new_item_priority), &att) {
                                    Ok(action) => {
                                        this.set_input_value(this.inputs.item_title.clone(), String::new(), w, cx);
                                        this.set_textarea_value(this.inputs.item_desc.clone(), String::new(), w, cx);
                                        this.set_textarea_value(this.inputs.item_attachments.clone(), String::new(), w, cx);
                                        this.dispatch(action, cx);
                                    }
                                    Err(err) => this.fail(err, cx),
                                }
                            });
                        }),
                    ),
            );

        let mut sections: Vec<AnyElement> = vec![
            new_item_card.into_any_element(),
            h_stack(8.).flex_wrap().justify_between().child(filter_row).into_any_element(),
        ];

        let groups = self.state.grouped_items(&bot.id, self.state.item_filter, now);
        if groups.is_empty() {
            sections.push(
                EmptyState::new(theme, "No matching items", "Create an item above or switch the filter to view completed work.")
                    .icon(icon_px(IconName::ListTodo, 22.))
                    .into_any_element(),
            );
        }

        for (group_key, list, total_pages) in groups {
            let page = self.state.item_group_page(&group_key);
            let group_label = match group_key.as_str() {
                "needs_you" => "Needs you", "working" => "In progress", "waiting" => "Waiting",
                "planned" => "Planned", "snoozed" => "Snoozed", _ => "Closed",
            };
            let mut head = SectionHead::new(theme, group_label).count(list.len());
            if total_pages > 1 {
                let (v_prev, v_next, k1, k2) = (cx.entity().clone(), cx.entity().clone(), group_key.clone(), group_key.clone());
                head = head.right(
                    h_stack(4.)
                        .child(btn(theme, SharedString::from(format!("item-group-prev-{group_key}")), "Prev").ghost().sm().on_click(move |_, _, cx| {
                            let k = k1.clone();
                            v_prev.update(cx, |this, cx| { let p = this.state.item_group_page(&k).saturating_sub(1); this.state.set_item_group_page(&k, p); cx.notify(); });
                        }))
                        .child(div().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(format!("page {}/{total_pages}", page + 1)))
                        .child(btn(theme, SharedString::from(format!("item-group-next-{group_key}")), "Next").ghost().sm().on_click(move |_, _, cx| {
                            let k = k2.clone();
                            v_next.update(cx, |this, cx| { let p = (this.state.item_group_page(&k) + 1).min(total_pages - 1); this.state.set_item_group_page(&k, p); cx.notify(); });
                        })),
                );
            }
            let cards = list.into_iter().map(|item| self.render_item_card(&item, &workers, now, cx)).collect::<Vec<_>>();
            sections.push(v_stack(10.).child(head).children(cards).into_any_element());
        }

        let total_items = self.state.snapshot.items.iter().filter(|i| i.bot_id == bot.id).count();
        v_stack(0.)
            .flex_1().min_h_0().min_w_0()
            .child(PageHeader::new(theme, "Items").count(total_items).subtitle(format!("Tasks, questions and suggestions tracked by {}", bot.name)))
            .child(PageBody::new("bots-tasks-scroll").children(sections))
            .into_any_element()
    }

    fn render_item_card(&self, item: &BotItem, workers: &[BotWorker], now: u64, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let expanded = self.state.selected_item_id.as_deref() == Some(item.id.as_str());
        let status_tone = match item.status {
            BotItemStatus::NeedsYou | BotItemStatus::Waiting => Tone::Warn,
            BotItemStatus::Working => Tone::Accent,
            BotItemStatus::Done => Tone::Ok,
            _ => Tone::Neutral,
        };
        let mut badges: Vec<AnyElement> = vec![PillBadge::new(theme, item_status_label(item.status), status_tone).into_any_element()];
        match item.priority {
            BotItemPriority::Urgent => badges.push(PillBadge::new(theme, "Urgent", Tone::Danger).into_any_element()),
            BotItemPriority::High => badges.push(PillBadge::new(theme, "High", Tone::Warn).into_any_element()),
            BotItemPriority::Low => badges.push(PillBadge::new(theme, "Low", Tone::Neutral).into_any_element()),
            BotItemPriority::Normal => {}
        }

        let mut meta = h_stack(12.).flex_wrap()
            .child(meta_item(theme, IconName::Clock, format!("Updated {}", format_relative_time(Some(item.updated_at), now))));
        if !is_item_closed(item.status) && now.saturating_sub(item.updated_at) > 86_400_000 {
            meta = meta.child(PillBadge::new(theme, "Stale", Tone::Warn));
        }
        if let Some(snoozed) = format_snooze_until_label(item.snoozed_until.as_deref(), now) {
            meta = meta.child(meta_item(theme, IconName::CalendarClock, snoozed));
        }

        let title_item = item.clone();
        let mut card = Card::new(theme)
            .child(
                div()
                    .id(SharedString::from(format!("item-title-{}", item.id))).cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.toggle_item_details(&title_item, w, cx)))
                    .child(card_title_row(theme, item.title.clone(), badges)),
            )
            .child(meta);

        if !item.description.trim().is_empty() {
            card = card.child(clamp_text(item.description.clone(), theme.type_scale.small, theme.fg_dim.to_hsla(), 2));
        }
        if let Some(q) = &item.question {
            card = card.child(Callout::new(theme, Tone::Warn, format!("Question: {}", q.prompt)).icon(icon_px(IconName::MessageSquare, 13.)));
        }
        if let Some(ans) = &item.owner_answer {
            card = card.child(Callout::new(theme, Tone::Ok, format!("Answer: {ans}")).icon(icon_px(IconName::CircleCheck, 13.)));
        }
        if !expanded && item.answer_delivery.is_some() {
            card = card.child(self.answer_delivery_row(item, true, cx));
        }
        // Links
        for link in &item.links {
            let (kind_lbl, link_kind, link_ref, item_id) = (
                match link.kind { BotItemLinkKind::Worker => "Worker", BotItemLinkKind::PullRequest => "PR", BotItemLinkKind::Worktree => "Worktree", _ => "Link" },
                link.kind, link.r#ref.clone(), item.id.clone(),
            );
            let mut lrow = h_stack(6.).flex_wrap()
                .child(PillBadge::new(theme, kind_lbl, Tone::Neutral))
                .child(meta_item(theme, IconName::Link, link.label.clone().unwrap_or_else(|| link.r#ref.clone())));
            if let Some(url) = link.url.clone().filter(|u| !u.trim().is_empty()) {
                let v_open = cx.entity().clone();
                lrow = lrow.child(btn(theme, SharedString::from(format!("link-open-{}-{}", item.id, link.r#ref)), "Open").ghost().sm().on_click(move |_, _, cx| {
                    let u = url.clone();
                    v_open.update(cx, |this, _| { this.emit(BotsViewEvent::OpenUrl(u)); this.flush_view_events(); });
                }));
            }
            let v_un = cx.entity().clone();
            lrow = lrow.child(btn(theme, SharedString::from(format!("link-unlink-{}-{}", item.id, link.r#ref)), "Unlink").ghost().sm().on_click(move |_, _, cx| {
                let (iid, lr) = (item_id.clone(), link_ref.clone());
                v_un.update(cx, |this, cx| { let a = this.state.item_unlink_action(&iid, link_kind, &lr); this.dispatch(a, cx); });
            }));
            card = card.child(lrow);
        }

        // Attachments
        for att in item.artifacts.iter().cloned().chain(item.updates.iter().flat_map(|u| u.attachments.iter().map(|a| a.path.clone()))) {
            let (p, v_open) = (att.clone(), cx.entity().clone());
            card = card.child(
                h_stack(6.).flex_wrap()
                    .child(meta_item(theme, IconName::Paperclip, att.clone()))
                    .child(btn(theme, SharedString::from(format!("att-open-{}-{att}", item.id)), "Open").ghost().sm().on_click(move |_, _, cx| {
                        let path = p.clone();
                        v_open.update(cx, |this, _| { this.emit(BotsViewEvent::OpenPath(path)); this.flush_view_events(); });
                    })),
            );
        }

        // Linked workers
        for w in workers.iter().filter(|w| item.links.iter().any(|l| l.kind == BotItemLinkKind::Worker && l.r#ref == w.id)) {
            let mut wrow = h_stack(6.).flex_wrap().child(meta_item(theme, IconName::Bot, format!("Worker {} · {}", w.title, w.status)));
            for act in ["diff", "merge", "clean", "stop"] {
                let (iid, wid, v_w) = (item.id.clone(), w.id.clone(), cx.entity().clone());
                wrow = wrow.child(btn(theme, SharedString::from(format!("worker-{act}-{iid}-{wid}")), act).ghost().sm().on_click(move |_, _, cx| {
                    let (iid, wid) = (iid.clone(), wid.clone());
                    v_w.update(cx, |this, _| { this.state.item_worker_event(&iid, &wid, act); this.flush_view_events(); });
                }));
            }
            card = card.child(wrow);
        }

        // PR status
        if let Some(Some(pr)) = self.state.item_pr_status.get(&item.id).cloned() {
            let summary = format!(
                "PR #{} · {} · {}{}{}",
                pr.number, pr.state, pr.title,
                pr.mergeable.as_deref().map(|m| format!(" · mergeable: {m}")).unwrap_or_default(),
                pr.checks_summary.as_deref().map(|c| format!(" · checks: {c}")).unwrap_or_default(),
            );
            let mut pr_row = h_stack(6.).flex_wrap().child(meta_item(theme, IconName::GitPullRequest, summary));
            if !pr.url.is_empty() {
                let (u, v_pr) = (pr.url.clone(), cx.entity().clone());
                pr_row = pr_row.child(btn(theme, SharedString::from(format!("pr-open-{}", item.id)), "Open PR").ghost().sm().on_click(move |_, _, cx| {
                    let url = u.clone();
                    v_pr.update(cx, |this, _| { this.emit(BotsViewEvent::OpenUrl(url)); this.flush_view_events(); });
                }));
            }
            card = card.child(pr_row);
        }

        // Expand toggle
        let (sel_item, v_exp) = (item.clone(), cx.entity().clone());
        card = card.child(Hairline::new(theme)).child(
            h_stack(6.).child(
                btn(theme, SharedString::from(format!("item-expand-{}", item.id)), if expanded { "Collapse" } else { "Details & edit" })
                    .ghost().sm()
                    .on_click(move |_, w, cx| { let it = sel_item.clone(); v_exp.update(cx, |this, cx| this.toggle_item_details(&it, w, cx)); }),
            ),
        );

        if expanded { card = card.child(self.render_item_detail(item, now, cx)); }
        card.into_any_element()
    }

    fn render_item_detail(&self, item: &BotItem, now: u64, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let id = item.id.clone();
        let (v_ep, v_es, v_at, v_lk, v_la, v_pr) = (
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
        );
        let (id_edit, id_att, id_link, id_pr) = (id.clone(), id.clone(), id.clone(), id.clone());

        let mut detail = InsetRow::new(theme)
            .gap(14.)
            .child(
                FormField::new(theme, "EDIT TASK").child(
                    v_stack(8.)
                        .child(text_input(theme, &self.inputs.item_edit_title))
                        .child(text_area(theme, &self.inputs.item_edit_desc))
                        .child(
                            h_stack(6.).flex_wrap().justify_between()
                                .child(btn(theme, SharedString::from(format!("item-edit-priority-{id}")), format!("Priority: {}", item_priority_label(self.state.item_edit.priority))).secondary().sm().on_click(move |_, _, cx| {
                                    v_ep.update(cx, |this, cx| { this.state.item_edit.priority = next_priority(this.state.item_edit.priority); cx.notify(); });
                                }))
                                .child(btn(theme, SharedString::from(format!("item-edit-save-{id}")), "Save changes").primary().sm().on_click(move |_, _, cx| {
                                    let iid = id_edit.clone();
                                    v_es.update(cx, |this, cx| {
                                        this.state.item_edit.title = this.inputs.item_edit_title.read(cx).value().to_string();
                                        this.state.item_edit.description = this.inputs.item_edit_desc.read(cx).value().to_string();
                                        match this.state.item_edit_action(&iid) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) }
                                    });
                                })),
                        ),
                ),
            );

        // Snooze presets
        if !is_item_closed(item.status) {
            let mut snooze = h_stack(6.).flex_wrap();
            for preset in SnoozePreset::ALL {
                let (iid, v_sn) = (id.clone(), cx.entity().clone());
                snooze = snooze.child(btn(theme, SharedString::from(format!("item-snooze-{id}-{}", preset.label())), preset.label()).ghost().sm().on_click(move |_, _, cx| {
                    let iid = iid.clone();
                    v_sn.update(cx, |this, cx| { let a = this.state.item_snooze_preset_action(&iid, preset, now); this.dispatch(a, cx); });
                }));
            }
            detail = detail.child(FormField::new(theme, "SNOOZE").child(snooze));
        }

        // Attach files
        detail = detail.child(
            FormField::new(theme, "ATTACH FILES").child(
                v_stack(8.)
                    .child(text_area(theme, &self.inputs.item_attachments))
                    .child(btn(theme, SharedString::from(format!("item-attach-{id}")), "Attach files").ghost().sm().on_click(move |_, w, cx| {
                        let iid = id_att.clone();
                        v_at.update(cx, |this, cx| {
                            let raw = this.inputs.item_attachments.read(cx).value().to_string();
                            match this.state.item_attach_action(&iid, &raw) {
                                Ok(a) => { this.set_textarea_value(this.inputs.item_attachments.clone(), String::new(), w, cx); this.dispatch(a, cx); }
                                Err(e) => this.fail(e, cx),
                            }
                        });
                    })),
            ),
        );

        // Link form + PR check
        detail = detail.child(
            FormField::new(theme, "LINKS").child(
                v_stack(8.)
                    .child(
                        h_stack(6.).flex_wrap()
                            .child(btn(theme, SharedString::from(format!("item-link-kind-{id}")), format!("Kind: {}", self.state.item_link.kind_label())).secondary().sm().on_click(move |_, _, cx| {
                                v_lk.update(cx, |this, cx| { this.state.item_link.cycle_kind(); cx.notify(); });
                            }))
                            .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.item_link_ref)))
                            .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.item_link_label)))
                            .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.item_link_url))),
                    )
                    .child(
                        h_stack(6.).flex_wrap()
                            .child(btn(theme, SharedString::from(format!("item-link-add-{id}")), "Add link").primary().sm().on_click(move |_, w, cx| {
                                let iid = id_link.clone();
                                v_la.update(cx, |this, cx| {
                                    this.state.item_link.r#ref = this.inputs.item_link_ref.read(cx).value().to_string();
                                    this.state.item_link.label = this.inputs.item_link_label.read(cx).value().to_string();
                                    this.state.item_link.url = this.inputs.item_link_url.read(cx).value().to_string();
                                    match this.state.item_link_action(&iid) {
                                        Ok(a) => {
                                            this.set_input_value(this.inputs.item_link_ref.clone(), String::new(), w, cx);
                                            this.set_input_value(this.inputs.item_link_label.clone(), String::new(), w, cx);
                                            this.set_input_value(this.inputs.item_link_url.clone(), String::new(), w, cx);
                                            this.dispatch(a, cx);
                                        }
                                        Err(e) => this.fail(e, cx),
                                    }
                                });
                            }))
                            .child(btn(theme, SharedString::from(format!("item-pr-check-{id}")), "Check PR status").ghost().sm().on_click(move |_, _, cx| {
                                let iid = id_pr.clone();
                                v_pr.update(cx, |this, cx| match this.state.item_pr_status_action(&iid) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                            })),
                    ),
            ),
        );

        // Answer box
        if !is_item_closed(item.status) {
            let hold = self.state.answer_hold;
            let (v_hd, v_as, id_ans) = (cx.entity().clone(), cx.entity().clone(), id.clone());
            detail = detail.child(
                FormField::new(theme, "ANSWER").child(
                    v_stack(8.)
                        .child(text_area(theme, &self.inputs.answer_text))
                        .child(text_area(theme, &self.inputs.answer_attachments))
                        .child(
                            h_stack(6.).flex_wrap().justify_between()
                                .child(
                                    btn(theme, SharedString::from(format!("item-answer-hold-{id}")), if hold { "Hold for batch: ON" } else { "Hold for batch: OFF" })
                                        .kind(if hold { mt_gpui_ui::ButtonKind::Secondary } else { mt_gpui_ui::ButtonKind::Ghost }).sm()
                                        .on_click(move |_, _, cx| v_hd.update(cx, |this, cx| { this.state.answer_hold = !this.state.answer_hold; cx.notify(); })),
                                )
                                .child(
                                    btn(theme, SharedString::from(format!("item-answer-send-{id}")), if hold { "Save held answer" } else { "Send answer" })
                                        .primary().sm()
                                        .on_click(move |_, w, cx| {
                                            let iid = id_ans.clone();
                                            v_as.update(cx, |this, cx| {
                                                let answer = this.inputs.answer_text.read(cx).value().to_string();
                                                let att = this.inputs.answer_attachments.read(cx).value().to_string();
                                                match this.state.item_answer_action_full(&iid, &answer, this.state.answer_hold, &att) {
                                                    Ok(a) => {
                                                        this.set_textarea_value(this.inputs.answer_text.clone(), String::new(), w, cx);
                                                        this.set_textarea_value(this.inputs.answer_attachments.clone(), String::new(), w, cx);
                                                        this.dispatch(a, cx);
                                                    }
                                                    Err(e) => this.fail(e, cx),
                                                }
                                            });
                                        }),
                                ),
                        ),
                ),
            );
        }
        if item.answer_delivery.is_some() {
            detail = detail.child(self.answer_delivery_row(item, true, cx));
        }

        // Action bar (Run / Done / Cancel / Delete)
        let (v_r, v_d, v_c, v_del) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let (id_r, id_d, id_c, id_del) = (id.clone(), id.clone(), id.clone(), id.clone());
        detail
            .child(Hairline::new(theme))
            .child(
                h_stack(6.).flex_wrap().justify_between()
                    .child(
                        h_stack(6.).flex_wrap()
                            .child(btn(theme, SharedString::from(format!("item-run-{id}")), "Run now").sm().on_click(move |_, _, cx| {
                                let iid = id_r.clone();
                                v_r.update(cx, |this, cx| this.dispatch(BotsAction::RunItem { item_id: iid }, cx));
                            }))
                            .child(btn(theme, SharedString::from(format!("item-done-{id}")), "Done").ghost().sm().on_click(move |_, _, cx| {
                                let iid = id_d.clone();
                                v_d.update(cx, |this, cx| { let a = this.state.item_status_action(&iid, BotItemStatus::Done); this.dispatch(a, cx); });
                            }))
                            .child(btn(theme, SharedString::from(format!("item-cancel-{id}")), "Cancel").ghost().sm().on_click(move |_, _, cx| {
                                let iid = id_c.clone();
                                v_c.update(cx, |this, cx| { let a = this.state.item_status_action(&iid, BotItemStatus::Canceled); this.dispatch(a, cx); });
                            })),
                    )
                    .child(btn(theme, SharedString::from(format!("item-delete-{id}")), "Delete").danger().sm().on_click(move |_, _, cx| {
                        let iid = id_del.clone();
                        v_del.update(cx, |this, cx| this.dispatch(BotsAction::DeleteItem { item_id: iid }, cx));
                    })),
            )
            .into_any_element()
    }
}
