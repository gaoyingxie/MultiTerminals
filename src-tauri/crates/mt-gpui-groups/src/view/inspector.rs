//! Right inspector drawer: Members & Routing settings + GROUP.md charter & shared artifacts.

use gpui::prelude::*;
use gpui::{div, px, relative, AnyElement, ClickEvent, Context, FontWeight, SharedString};
use mt_gpui_theme::gpui_compat::{compact_input, Textarea};
use mt_gpui_theme::{Color, GraphiteTheme};
use mt_gpui_ui::{
    h_stack, v_stack, ActionChip, Button, Callout, Card, EllipsisLine, FormField, IconButton,
    InsetRow, PillBadge, SectionHead, SegmentedControl, SegmentedOption, Tone,
};
use mt_plugin_bots::types::BotStatus;
use mt_plugin_groups::groups::{BotGroup, BotGroupReplyMode};

use crate::avatar::resolve_bot_avatar;
use crate::model::{format_artifact_size, parent_artifact_dir, reply_mode_description};
use crate::state::{DrawerTab, GroupFilesState};

use super::{
    accent_for_bot, avatar_el, muted_text, reply_mode_segmented, svg, GroupsView, ICON_FILE_TEXT,
    ICON_PLUS, ICON_USERS,
};

fn editor_status(theme: &GraphiteTheme, saving: bool, dirty: bool, saved: bool, idle: &'static str) -> (&'static str, Color) {
    if saving { ("Saving…", theme.fg_faint) }
    else if dirty { ("Unsaved changes", theme.warn) }
    else if saved { ("Saved", theme.ok) }
    else { (idle, theme.fg_faint) }
}

impl GroupsView {
    pub(super) fn render_settings_panel(&mut self, group: &BotGroup, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let gid = group.id.clone();

        // Same header shape as the Files & Charter panel: title on the left,
        // one Close button on the right.
        let header = h_stack(8.).justify_between().pb(px(10.)).border_b_1().border_color(theme.rule.to_hsla())
            .child(SectionHead::new(theme, "Members & Routing").icon(svg(ICON_USERS, 13., theme.fg_dim.to_hsla())))
            .child(
                Button::new(theme, SharedString::from(format!("settings-close-{gid}")), "Close")
                    .ghost().xs().icon(svg("icons/x.svg", 11., theme.fg_dim.to_hsla()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.state.settings_open = false; cx.notify(); })),
            );
        let mut col = v_stack(12.).p(px(12.)).border_b_1().border_color(theme.rule.to_hsla()).child(header);

        if let Some(rename) = self.state.rename.clone() {
            col = col.child(
                Card::new(theme).padding(10.0).gap(8.0)
                    .child(FormField::new(theme, "Group name").error(rename.error).child(compact_input(&self.rename_input)))
                    .child(
                        h_stack(6.)
                            .child(
                                Button::new(theme, SharedString::from(format!("rename-save-{gid}")), if rename.saving { "Saving…" } else { "Save" })
                                    .primary().sm().disabled(rename.saving)
                                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.save_rename(w, cx))),
                            )
                            .child(
                                Button::new(theme, SharedString::from(format!("rename-cancel-{gid}")), "Cancel").ghost().sm()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| { this.state.rename = None; cx.notify(); })),
                            ),
                    ),
            );
        } else {
            let gid_ren = gid.clone();
            col = col.child(
                Card::new(theme).padding(10.0).child(
                    h_stack(8.).justify_between()
                        .child(
                            v_stack(2.).flex_1().min_w_0()
                                .child(muted_text(theme.type_scale.small, theme.fg_faint, "Group name").font_weight(FontWeight::SEMIBOLD))
                                .child(EllipsisLine::new(group.name.clone(), theme.type_scale.base_sm, theme.fg.to_hsla()).weight(FontWeight::MEDIUM)),
                        )
                        .child(
                            Button::new(theme, SharedString::from(format!("rename-start-{gid}")), "Rename").secondary().xs()
                                .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                                    this.state.begin_rename(&gid_ren);
                                    this.sync_panel_inputs(w, cx);
                                    cx.notify();
                                })),
                        ),
                ),
            );
        }

        let metas = self.state.member_metas(&gid);
        let member_count = group.members.len();
        let effective_default = group.default_bot_id.clone().or_else(|| group.members.first().map(|m| m.bot_id.clone()));
        let mut members_box = InsetRow::new(theme).padding(4.0).gap(2.0);
        for member in &group.members {
            let bot_id = member.bot_id.clone();
            let meta = metas.iter().find(|m| m.bot_id == bot_id);
            let name = meta.map(|m| m.name.clone()).unwrap_or_else(|| self.state.bot_display_name(&bot_id));
            let role = meta.map(|m| m.role.clone()).unwrap_or_default();
            let paused = meta.is_some_and(|m| m.paused());
            let bot = self.state.bot(&bot_id);
            let avatar = resolve_bot_avatar(bot, &bot_id, &name);
            let accent = accent_for_bot(&theme, bot);
            let is_default = effective_default.as_deref() == Some(bot_id.as_str());
            let status_copy = if paused { "Paused".into() } else if role.is_empty() { "Active".into() } else { format!("Active · {role}") };

            let mut row = h_stack(8.)
                .px(px(6.)).py(px(5.)).rounded(px(3.)).hover(|s| s.bg(theme.row_hover.to_hsla()))
                .child(avatar_el(&theme, &avatar, accent, 22.0))
                .child(
                    v_stack(1.).flex_1().min_w_0()
                        .child(EllipsisLine::new(name, theme.type_scale.base_sm, theme.fg.to_hsla()).weight(FontWeight::MEDIUM))
                        .child(EllipsisLine::new(status_copy, 10.5, if paused { theme.warn } else { theme.fg_faint }.to_hsla())),
                );
            if is_default { row = row.child(PillBadge::new(theme, "default", Tone::Accent)); }
            if group.reply_mode == BotGroupReplyMode::Bot && !is_default {
                let (gid_def, bid_def) = (gid.clone(), bot_id.clone());
                row = row.child(
                    IconButton::new(theme, SharedString::from(format!("set-default-{gid}-{bot_id}")), svg("icons/check.svg", 11., theme.fg_dim.to_hsla()))
                        .size(22.0).tooltip("Set as default responder")
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            let patch = this.state.default_bot_request(Some(bid_def.clone()));
                            this.update_group_settings(&gid_def, patch, w, cx);
                        })),
                );
            }
            if member_count > 1 {
                let (gid_rm, bid_rm) = (gid.clone(), bot_id.clone());
                row = row.child(
                    IconButton::new(theme, SharedString::from(format!("panel-rm-{gid}-{bot_id}")), svg("icons/x.svg", 11., theme.danger.to_hsla()))
                        .danger().size(22.0).tooltip("Remove from group")
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.remove_member(&gid_rm, &bid_rm, w, cx))),
                );
            }
            members_box = members_box.child(row);
        }
        if member_count == 0 {
            members_box = members_box.child(muted_text(theme.type_scale.micro, theme.fg_faint, "No members yet — add a bot below.").p(px(6.)));
        }
        col = col.child(FormField::new(theme, "Members").child(members_box));

        let available: Vec<(String, String, bool)> = self.state.available_bots_for_group(&gid)
            .into_iter().map(|b| (b.id.clone(), b.name.clone(), b.status == BotStatus::Paused)).collect();
        if available.is_empty() {
            col = col.child(FormField::new(theme, "Add member").child(
                InsetRow::new(theme).padding(8.0).child(muted_text(theme.type_scale.micro, theme.fg_faint, "All bots are already in this group")),
            ));
        } else {
            let mut add_box = InsetRow::new(theme).padding(4.0).gap(2.0);
            for (bot_id, name, paused) in available {
                let bot = self.state.bot(&bot_id);
                let avatar = resolve_bot_avatar(bot, &bot_id, &name);
                let accent = accent_for_bot(&theme, bot);
                let (gid_add, bid_add) = (gid.clone(), bot_id.clone());
                let label = if paused { format!("{name} (paused)") } else { name };
                add_box = add_box.child(
                    h_stack(8.)
                        .px(px(6.)).py(px(5.)).rounded(px(3.)).hover(|s| s.bg(theme.row_hover.to_hsla()))
                        .child(avatar_el(&theme, &avatar, accent, 18.0))
                        .child(div().flex_1().min_w_0().child(EllipsisLine::new(label, theme.type_scale.small, if paused { theme.fg_faint } else { theme.fg_dim }.to_hsla())))
                        .child(
                            Button::new(theme, SharedString::from(format!("add-{gid}-{bot_id}")), "Add")
                                .ghost().xs().icon(svg(ICON_PLUS, 11., theme.fg_dim.to_hsla()))
                                .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.add_member(&gid_add, &bid_add, w, cx))),
                        ),
                );
            }
            col = col.child(FormField::new(theme, "Add member").child(add_box));
        }

        let gid_mode = gid.clone();
        col = col.child(
            FormField::new(theme, "Reply mode")
                .hint(reply_mode_description(group.reply_mode))
                .child(reply_mode_segmented(theme, format!("panel-mode-{gid}"), group.reply_mode, cx, move |this, mode, w, cx| {
                    if let Some(patch) = this.state.quick_switch_request(&gid_mode, mode) {
                        this.update_group_settings(&gid_mode, patch, w, cx);
                    }
                })),
        );

        if group.reply_mode == BotGroupReplyMode::Bot && !group.members.is_empty() {
            let mut def_row = h_stack(4.).flex_wrap();
            for member in &group.members {
                let bot_id = member.bot_id.clone();
                let name = self.state.bot_display_name(&bot_id);
                let (gid_def, bid_def) = (gid.clone(), bot_id.clone());
                def_row = def_row.child(
                    ActionChip::new(theme, SharedString::from(format!("panel-default-{gid}-{bot_id}")), name)
                        .active(effective_default.as_deref() == Some(bot_id.as_str()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            let patch = this.state.default_bot_request(Some(bid_def.clone()));
                            this.update_group_settings(&gid_def, patch, w, cx);
                        })),
                );
            }
            col = col.child(FormField::new(theme, "Default bot").child(def_row));
        }

        let gid_peer = gid.clone();
        col = col.child(
            Card::new(theme).padding(10.0).child(
                h_stack(8.)
                    .child(
                        v_stack(2.).flex_1().min_w_0()
                            .child(muted_text(theme.type_scale.base_sm, theme.fg, "Allow peer @mentions").font_weight(FontWeight::MEDIUM))
                            .child(muted_text(10.5, theme.fg_faint, "Off by default. Lets one bot trigger another via @mention with a hard cap of max 2 hops per round.").line_height(relative(1.4))),
                    )
                    .child(
                        ActionChip::new(theme, SharedString::from(format!("panel-peer-{gid}")), if group.allow_peer_mentions { "On" } else { "Off" })
                            .active(group.allow_peer_mentions)
                            .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                                if let Some(patch) = this.state.peer_toggle_request(&gid_peer) {
                                    this.update_group_settings(&gid_peer, patch, w, cx);
                                }
                            })),
                    ),
            ),
        );

        col.child(muted_text(theme.type_scale.micro, theme.fg_faint, "Group instructions (GROUP.md) and shared artifacts live in Files & Charter.").line_height(relative(1.4)))
            .into_any_element()
    }

    pub(super) fn render_files_panel(&mut self, group_id: &str, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let gid = group_id.to_string();
        let Some(files) = self.state.files_state(&gid).cloned() else { return div().into_any_element(); };

        let weak_tab = cx.entity().downgrade();
        let (gid_tab, gid_close) = (gid.clone(), gid.clone());
        let tabs = SegmentedControl::new(
            theme,
            format!("files-tab-{gid}"),
            vec![SegmentedOption::new(DrawerTab::Charter, "GROUP.md"), SegmentedOption::new(DrawerTab::Artifacts, "Artifacts")],
            files.tab,
        )
        .on_select(move |tab, w, cx| {
            if let Some(view) = weak_tab.upgrade() {
                view.update(cx, |this, cx| {
                    this.state.ensure_files_state(&gid_tab).tab = tab;
                    this.sync_panel_inputs(w, cx);
                    this.ensure_files_loaded(&gid_tab, w, cx);
                    cx.notify();
                });
            }
        });

        let header = h_stack(8.).justify_between().pb(px(10.)).border_b_1().border_color(theme.rule.to_hsla())
            .child(tabs)
            .child(
                Button::new(theme, SharedString::from(format!("files-close-{gid}")), "Close")
                    .ghost().xs().icon(svg("icons/x.svg", 11., theme.fg_dim.to_hsla()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| { this.state.ensure_files_state(&gid_close).open = false; cx.notify(); })),
            );

        let body = match files.tab {
            DrawerTab::Charter => self.render_charter_tab(&gid, &files, cx),
            DrawerTab::Artifacts => self.render_artifacts_tab(&gid, &files, cx),
        };

        v_stack(12.).p(px(12.)).border_b_1().border_color(theme.rule.to_hsla()).child(header).child(body).into_any_element()
    }

    fn render_charter_tab(&self, gid: &str, files: &GroupFilesState, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut col = v_stack(10.).child(
            muted_text(theme.type_scale.small, theme.fg_dim, "Shared GROUP.md charter and rules visible to every bot in this group.").line_height(relative(1.4)),
        );
        if let Some(err) = &files.charter_error { col = col.child(Callout::new(theme, Tone::Danger, err.clone())); }
        if files.charter_loading && !files.charter_loaded {
            return col.child(muted_text(theme.type_scale.small, theme.fg_faint, "Loading GROUP.md…").py(px(12.))).into_any_element();
        }
        if !files.charter_loaded { return col.into_any_element(); }

        let dirty = files.charter_dirty();
        let (status, status_color) = editor_status(&theme, files.charter_saving, dirty, files.charter_saved_notice, "Up to date");
        let gid_revert = gid.to_string();
        col.child(Textarea::new(&self.charter_input).h(px(220.)).bg(theme.canvas.to_hsla()))
            .child(
                h_stack(6.).justify_between()
                    .child(muted_text(theme.type_scale.micro, status_color, status).min_w_0())
                    .child(
                        h_stack(6.)
                            .child(
                                Button::new(theme, SharedString::from(format!("charter-revert-{gid}")), "Revert")
                                    .ghost().xs().disabled(!dirty || files.charter_saving)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                                        let orig = this.state.ensure_files_state(&gid_revert).charter_original.clone();
                                        let f = this.state.ensure_files_state(&gid_revert);
                                        f.charter_draft = orig.clone();
                                        f.charter_saved_notice = false;
                                        this.charter_input.update(cx, |input, cx| input.set_value(orig, w, cx));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new(theme, SharedString::from(format!("charter-save-{gid}")), if files.charter_saving { "Saving…" } else { "Save" })
                                    .primary().xs().disabled(!dirty || files.charter_saving)
                                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.save_charter(w, cx))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_artifacts_tab(&self, gid: &str, files: &GroupFilesState, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let gid_refresh = gid.to_string();
        let mut col = v_stack(10.).child(
            h_stack(6.).justify_between()
                .child(EllipsisLine::new(format!("artifacts/{}", files.current_dir), 11.0, theme.fg_dim.to_hsla()))
                .child(
                    IconButton::new(theme, SharedString::from(format!("art-refresh-{gid}")), svg("icons/refresh-cw.svg", 11., theme.fg_dim.to_hsla()))
                        .size(22.0).tooltip("Refresh folder")
                        .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                            let dir = this.state.files_state(&gid_refresh).map(|f| f.current_dir.clone()).unwrap_or_default();
                            this.load_artifacts_dir(&gid_refresh, dir, w, cx);
                        })),
                ),
        );

        if !files.current_dir.is_empty() {
            let (gid_up, up_dir) = (gid.to_string(), parent_artifact_dir(&files.current_dir));
            col = col.child(
                Button::new(theme, SharedString::from(format!("art-up-{gid}")), "Up")
                    .ghost().xs().icon(svg("icons/arrow-up.svg", 11., theme.fg_dim.to_hsla()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                        let f = this.state.ensure_files_state(&gid_up);
                        f.current_dir = up_dir.clone();
                        f.dir_error = None;
                        this.load_artifacts_dir(&gid_up, up_dir.clone(), w, cx);
                        cx.notify();
                    })),
            );
        }

        if files.new_file_open {
            let gid_cancel = gid.to_string();
            col = col.child(
                Card::new(theme).padding(10.0).gap(6.0)
                    .child(FormField::new(theme, "New artifact path").error(files.new_file_error.clone()).child(compact_input(&self.new_artifact_input)))
                    .child(
                        h_stack(6.)
                            .child(
                                Button::new(theme, SharedString::from(format!("art-create-go-{gid}")), "Create").primary().xs()
                                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.create_artifact(w, cx))),
                            )
                            .child(
                                Button::new(theme, SharedString::from(format!("art-create-cancel-{gid}")), "Cancel").ghost().xs()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                                        let f = this.state.ensure_files_state(&gid_cancel);
                                        f.new_file_open = false;
                                        f.new_file_path.clear();
                                        f.new_file_error = None;
                                        this.new_artifact_input.update(cx, |input, cx| input.set_value("", w, cx));
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        } else {
            let gid_new = gid.to_string();
            col = col.child(
                Button::new(theme, SharedString::from(format!("art-new-{gid}")), "New file")
                    .secondary().xs().icon(svg("icons/file-plus.svg", 11., theme.fg.to_hsla()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| { this.state.ensure_files_state(&gid_new).new_file_open = true; cx.notify(); })),
            );
        }

        if let Some(err) = &files.dir_error { col = col.child(Callout::new(theme, Tone::Danger, err.clone())); }
        if files.dir_loading && !files.dir_entries.contains_key(&files.current_dir) {
            col = col.child(muted_text(theme.type_scale.small, theme.fg_faint, "Loading artifacts…").py(px(8.)));
        } else {
            let entries = files.dir_entries.get(&files.current_dir).cloned().unwrap_or_default();
            if entries.is_empty() {
                col = col.child(InsetRow::new(theme).padding(12.0).child(muted_text(theme.type_scale.base_sm, theme.fg_faint, "No files in this folder yet.").w_full().text_center()));
            } else {
                let mut list = v_stack(2.);
                for entry in entries {
                    let is_selected = files.selected_path.as_deref() == Some(entry.rel_path.as_str());
                    let (gid_row, path, is_dir) = (gid.to_string(), entry.rel_path.clone(), entry.is_dir);
                    let display = if is_dir { format!("{}/", entry.name) } else { entry.name.clone() };
                    list = list.child(
                        h_stack(6.)
                            .id(SharedString::from(format!("art-row-{gid}-{}", entry.rel_path)))
                            .px(px(6.)).py(px(4.)).rounded(px(3.)).cursor_pointer().border_1()
                            .border_color(if is_selected { theme.accent_ring.to_hsla() } else { gpui::transparent_black() })
                            .bg(if is_selected { theme.accent_wash.to_hsla() } else { gpui::transparent_black() })
                            .when(!is_selected, |d| d.hover(|s| s.bg(theme.row_hover.to_hsla())))
                            .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| {
                                if is_dir {
                                    let f = this.state.ensure_files_state(&gid_row);
                                    f.current_dir = path.clone();
                                    f.dir_error = None;
                                    this.load_artifacts_dir(&gid_row, path.clone(), w, cx);
                                    cx.notify();
                                } else {
                                    this.open_artifact_file(&gid_row, &path, w, cx);
                                }
                            }))
                            .child(svg(if is_dir { "icons/folder.svg" } else { ICON_FILE_TEXT }, 12., if is_dir { theme.fg_dim } else { theme.fg_faint }.to_hsla()))
                            .child(div().flex_1().min_w_0().child(EllipsisLine::new(display, theme.type_scale.small, theme.fg.to_hsla())))
                            .when(!is_dir, |d| d.child(muted_text(10.5, theme.fg_faint, format_artifact_size(entry.size)).flex_none())),
                    );
                }
                col = col.child(list);
            }
        }

        if let Some(rel_path) = &files.selected_path {
            col = col.child(self.render_selected_artifact(gid, rel_path, files, cx));
        }
        col.into_any_element()
    }

    fn render_selected_artifact(&self, gid: &str, rel_path: &str, files: &GroupFilesState, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut box_col = v_stack(8.).pt(px(8.)).border_t_1().border_color(theme.rule.to_hsla())
            .child(EllipsisLine::new(rel_path.to_string(), 10.5, theme.fg_dim.to_hsla()));
        if let Some(err) = &files.file_error { box_col = box_col.child(Callout::new(theme, Tone::Danger, err.clone())); }
        if files.file_loading {
            return box_col.child(muted_text(theme.type_scale.small, theme.fg_faint, "Loading file…")).into_any_element();
        }
        let Some(data) = &files.file_data else { return box_col.into_any_element(); };
        if data.binary {
            return box_col.child(muted_text(theme.type_scale.small, theme.fg_faint, "Binary file preview is not supported.")).into_any_element();
        }
        if data.truncated {
            return box_col.child(
                div().p(px(8.)).rounded(px(theme.metrics.radius))
                    .border_1().border_color(theme.warn.to_hsla().opacity(0.4)).bg(theme.canvas.to_hsla())
                    .text_size(px(11.5)).line_height(relative(1.45)).text_color(theme.fg_dim.to_hsla())
                    .child(SharedString::from(data.content.clone().unwrap_or_default())),
            ).into_any_element();
        }
        let dirty = files.artifact_dirty();
        let (status, status_color) = editor_status(&theme, files.file_saving, dirty, files.file_saved_notice, "");
        let (gid_del, path_del) = (gid.to_string(), rel_path.to_string());
        box_col
            .child(Textarea::new(&self.artifact_input).h(px(180.)).bg(theme.canvas.to_hsla()))
            .child(
                h_stack(6.).justify_between()
                    .child(muted_text(theme.type_scale.micro, status_color, status).min_w_0())
                    .child(
                        h_stack(6.)
                            .child(
                                Button::new(theme, SharedString::from(format!("art-save-{gid}")), if files.file_saving { "Saving…" } else { "Save" })
                                    .primary().xs().disabled(!dirty || files.file_saving)
                                    .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.save_artifact(w, cx))),
                            )
                            .child(
                                Button::new(theme, SharedString::from(format!("art-del-{gid}")), "Delete")
                                    .danger().xs().disabled(files.deleting)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, w, cx| this.delete_artifact(&gid_del, &path_del, w, cx))),
                            ),
                    ),
            )
            .into_any_element()
    }
}
