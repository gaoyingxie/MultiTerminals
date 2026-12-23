//! Edit, delete, run transcript, takeover, import, and export modals for [`BotsView`]
//! built on `mt_gpui_ui::ModalShell`.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, Context, ExternalPaths, IntoElement, SharedString, Window};
use mt_gpui_ui::{h_stack, v_stack, ButtonKind, Callout, Card, FormField, ModalShell, Tone};
use mt_plugin_bots::import_sources::ExternalBotApp;
use mt_plugin_bots::types::BotAgent;

use crate::actions::BotsAction;
use crate::chrome::{btn, text_area, text_input, toggle_switch};
use crate::forms::{effort_label, next_effort_for_agent, next_permission, permission_label};
use crate::model::{bot_initials, mascot_avatar, pickable_mascot_ids};
use crate::view::{accent_hsla, text_block, BotsView};

use super::{
    avatar_clipboard_payload, looks_like_avatar_image_path, pick_avatar_file,
    AvatarClipboardPayload, ACCENT_COLORS, AVATAR_EMOJIS,
};

impl BotsView {
    pub(super) fn render_edit_modal(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else { return div().into_any_element(); };
        let draft = self.state.edit_draft.clone();
        let avatar = self.avatar(&bot.name, &bot.avatar, bot.accent_color, 44.);
        let agent_lbl = match draft.agent { BotAgent::Pi => "Pi", BotAgent::Claude => "Claude", BotAgent::Codex => "Codex" };
        let pool = pickable_mascot_ids();
        let next_mascot = mascot_avatar(pool[pool.iter().position(|m| bot.avatar == mascot_avatar(m)).map(|i| (i + 1) % pool.len()).unwrap_or(0)]);
        let next_emoji = AVATAR_EMOJIS.iter().position(|e| *e == bot.avatar).map(|i| AVATAR_EMOJIS[(i + 1) % AVATAR_EMOJIS.len()]).unwrap_or(AVATAR_EMOJIS[0]);

        let (v_m, v_e, v_i, v_u, v_p, v_un, v_rm) = (
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
        );
        let (bid_m, bid_e, bid_i, bid_u, bid_p, bid_un, bid_rm, bid_drop) = (
            bot.id.clone(), bot.id.clone(), bot.id.clone(), bot.id.clone(),
            bot.id.clone(), bot.id.clone(), bot.id.clone(), bot.id.clone(),
        );
        let bot_name = bot.name.clone();
        let mut av_btns = h_stack(4.).flex_wrap()
            .child(btn(theme, "edit-avatar-mascot", "Next mascot").ghost().sm().on_click(move |_, _, cx| {
                let (id, next) = (bid_m.clone(), next_mascot.clone());
                v_m.update(cx, |this, cx| match this.state.set_bot_avatar_action(&id, &next) {
                    Ok(a) => { this.state.edit_avatar_status = None; this.state.edit_avatar_error = false; this.dispatch(a, cx); }
                    Err(e) => this.fail(e, cx),
                });
            }))
            .child(btn(theme, "edit-avatar-emoji", format!("Emoji {next_emoji}")).ghost().sm().on_click(move |_, _, cx| {
                let id = bid_e.clone();
                v_e.update(cx, |this, cx| match this.state.set_bot_avatar_action(&id, next_emoji) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
            }))
            .child(btn(theme, "edit-avatar-initials", "Initials").ghost().sm().on_click(move |_, _, cx| {
                let (id, val) = (bid_i.clone(), format!("text:{}", bot_initials(&bot_name)));
                v_i.update(cx, |this, cx| match this.state.set_bot_avatar_action(&id, &val) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
            }))
            .child(btn(theme, "edit-avatar-upload", "Upload…").ghost().sm().on_click(move |_, _, cx| {
                if let Some(p) = pick_avatar_file() { let id = bid_u.clone(); v_u.update(cx, |this, cx| this.apply_edit_avatar_path(&id, p, cx)); }
            }))
            .child(btn(theme, "edit-avatar-paste", "Paste").ghost().sm().on_click(move |_, _, cx| {
                let payload = cx.read_from_clipboard().and_then(|item| avatar_clipboard_payload(&item));
                let id = bid_p.clone();
                v_p.update(cx, |this, cx| match payload {
                    Some(AvatarClipboardPayload::Bytes(b)) => this.apply_edit_avatar_result(&id, crate::model::crop_avatar_bytes(&b), cx),
                    Some(AvatarClipboardPayload::Path(p)) => this.apply_edit_avatar_path(&id, p, cx),
                    None => this.apply_edit_avatar_result(&id, Err("Clipboard has no image.".into()), cx),
                });
            }));
        if self.state.edit_avatar_undo.is_some() {
            av_btns = av_btns.child(btn(theme, "edit-avatar-undo", "Undo").ghost().sm().on_click(move |_, _, cx| {
                let id = bid_un.clone();
                v_un.update(cx, |this, cx| {
                    if let Some(prev) = this.state.undo_edit_avatar() {
                        match this.state.set_bot_avatar_action(&id, &prev) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) }
                    }
                });
            }));
        }
        if bot.avatar.starts_with("data:image/") {
            av_btns = av_btns.child(btn(theme, "edit-avatar-remove", "Remove").ghost().sm().on_click(move |_, _, cx| {
                let id = bid_rm.clone();
                v_rm.update(cx, |this, cx| {
                    if let Some(next) = this.state.remove_edit_avatar() {
                        match this.state.set_bot_avatar_action(&id, &next) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) }
                    }
                });
            }));
        }

        let mut accents = h_stack(5.).flex_wrap();
        for (c, lbl) in ACCENT_COLORS {
            let v_ac = cx.entity().clone();
            let sel = draft.accent_color == c;
            accents = accents.child(
                div().id(SharedString::from(format!("edit-accent-{lbl}"))).size(px(18.)).rounded_full().bg(accent_hsla(c)).cursor_pointer()
                    .border_2().border_color(if sel { theme.fg.to_hsla() } else { gpui::transparent_black() })
                    .on_click(move |_, _, cx| v_ac.update(cx, |this, cx| { this.state.edit_draft.accent_color = c; cx.notify(); })),
            );
        }

        let (v_ag, v_ef, v_pm) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let mut body = v_stack(10.)
            .id("edit-modal-body").max_h(px(520.)).overflow_y_scroll()
            .on_drop::<ExternalPaths>(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                if let Some(p) = paths.paths().first().filter(|p| looks_like_avatar_image_path(p)) {
                    this.apply_edit_avatar_path(&bid_drop, p.clone(), cx);
                }
            }))
            .child(FormField::new(theme, "PICTURE").child(h_stack(8.).child(avatar).child(v_stack(4.).flex_1().child(av_btns).child(accents))));
        if let Some(st) = &self.state.edit_avatar_status {
            body = body.child(Callout::new(theme, if self.state.edit_avatar_error { Tone::Danger } else { Tone::Ok }, st.clone()));
        }
        body = body
            .child(FormField::new(theme, "NAME").child(text_input(theme, &self.inputs.edit_name)))
            .child(FormField::new(theme, "ROLE").child(text_input(theme, &self.inputs.edit_role)))
            .child(
                h_stack(6.).flex_wrap()
                    .child(btn(theme, "edit-agent", format!("Agent: {agent_lbl}")).ghost().sm().on_click(move |_, _, cx| {
                        v_ag.update(cx, |this, cx| {
                            this.state.edit_draft.agent = match this.state.edit_draft.agent { BotAgent::Pi => BotAgent::Claude, BotAgent::Claude => BotAgent::Codex, BotAgent::Codex => BotAgent::Pi };
                            cx.notify();
                        });
                    }))
                    .child(btn(theme, "edit-effort", format!("Effort: {}", effort_label(&draft.effort))).ghost().sm().on_click(move |_, w, cx| {
                        v_ef.update(cx, |this, cx| {
                            this.state.edit_draft.effort = next_effort_for_agent(this.state.edit_draft.agent, &this.state.edit_draft.effort).into();
                            this.sync_edit_inputs(w, cx);
                            cx.notify();
                        });
                    }))
                    .child(btn(theme, "edit-permission", format!("Permission: {}", permission_label(&draft.permission))).ghost().sm().on_click(move |_, w, cx| {
                        v_pm.update(cx, |this, cx| {
                            this.state.edit_draft.permission = next_permission(&this.state.edit_draft.permission).into();
                            this.sync_edit_inputs(w, cx);
                            cx.notify();
                        });
                    })),
            )
            .child(FormField::new(theme, "PROVIDER").child(text_input(theme, &self.inputs.edit_provider)))
            .child(FormField::new(theme, "MODEL").child(text_input(theme, &self.inputs.edit_model)))
            .child(FormField::new(theme, "EFFORT").child(text_input(theme, &self.inputs.edit_effort)))
            .child(FormField::new(theme, "PERMISSION").child(text_input(theme, &self.inputs.edit_permission)));

        let (v_cl1, v_cl2, v_sv) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        ModalShell::new(theme, "bots-edit-modal", format!("Edit {}", bot.name))
            .width(560.).max_height(680.)
            .on_close(move |_, _, cx| v_cl1.update(cx, |this, cx| { this.state.edit_open = false; cx.notify(); }))
            .body(body)
            .footer_action(btn(theme, "edit-cancel", "Cancel").ghost().on_click(move |_, _, cx| v_cl2.update(cx, |this, cx| { this.state.edit_open = false; cx.notify(); })))
            .footer_action(btn(theme, "edit-save", "Save changes").primary().on_click(move |_, _, cx| {
                v_sv.update(cx, |this, cx| {
                    this.state.edit_draft.name = this.inputs.edit_name.read(cx).value().to_string();
                    this.state.edit_draft.role = this.inputs.edit_role.read(cx).value().to_string();
                    this.state.edit_draft.model = this.inputs.edit_model.read(cx).value().to_string();
                    this.state.edit_draft.provider = this.inputs.edit_provider.read(cx).value().to_string();
                    this.state.edit_draft.effort = this.inputs.edit_effort.read(cx).value().to_string();
                    this.state.edit_draft.permission = this.inputs.edit_permission.read(cx).value().to_string();
                    match this.state.edit_save_action() {
                        Ok(a) => { this.state.edit_open = false; this.dispatch(a, cx); }
                        Err(e) => this.fail(e, cx),
                    }
                });
            }))
            .into_any_element()
    }

    pub(super) fn render_delete_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(modal) = self.state.delete_modal.clone() else { return div().into_any_element(); };
        let (v_cl1, v_cl2, v_tg, v_ok) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let body = v_stack(10.)
            .child(text_block(format!("Delete '{}' from the workspace? Its tasks, automations, and runs are removed.", modal.bot_name), theme.type_scale.small, theme.fg_dim.to_hsla()))
            .child(toggle_switch(theme, "delete-files-toggle", modal.delete_files, "Also delete bot home directory files on disk").on_click(move |_, _, cx| {
                v_tg.update(cx, |this, cx| { if let Some(m) = this.state.delete_modal.as_mut() { m.delete_files = !m.delete_files; } cx.notify(); });
            }));
        ModalShell::new(theme, "bots-delete-modal", "Delete bot?")
            .width(460.)
            .on_close(move |_, _, cx| v_cl1.update(cx, |this, cx| { this.state.delete_modal = None; cx.notify(); }))
            .body(body)
            .footer_action(btn(theme, "delete-cancel", "Cancel").ghost().on_click(move |_, _, cx| v_cl2.update(cx, |this, cx| { this.state.delete_modal = None; cx.notify(); })))
            .footer_action(btn(theme, "delete-confirm", "Delete bot").danger().on_click(move |_, _, cx| {
                v_ok.update(cx, |this, cx| match this.state.confirm_delete_action() {
                    Ok(a) => { this.synced_profile_key = None; this.synced_knowledge_key = None; this.dispatch(a, cx); }
                    Err(e) => this.fail(e, cx),
                });
            }))
            .into_any_element()
    }

    pub(super) fn render_transcript_drawer(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(t) = self.state.run_transcript.clone() else { return div().into_any_element(); };
        let (has_prev, has_next, run_id) = (self.state.run_transcript_prev_action().is_some(), self.state.run_transcript_next_action().is_some(), t.run_id.clone());
        let mut body = v_stack(6.).id("transcript-body").max_h(px(460.)).overflow_y_scroll()
            .child(text_block(
                format!("Showing {} line(s) from offset {} of {}{}", t.lines.len(), t.offset, t.total, if t.truncated { " · truncated" } else { "" }),
                theme.type_scale.micro, theme.fg_faint.to_hsla(),
            ));
        if t.lines.is_empty() {
            body = body.child(text_block("No transcript lines recorded.", theme.type_scale.small, theme.fg_faint.to_hsla()));
        }
        for (idx, line) in t.lines.iter().enumerate() {
            body = body.child(div().id(SharedString::from(format!("transcript-line-{idx}"))).text_size(px(theme.type_scale.micro)).text_color(theme.fg_dim.to_hsla()).child(line.clone()));
        }
        let (v_cl, v_pr, v_nx, v_co) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let mut shell = ModalShell::new(theme, "bots-transcript-modal", format!("Run transcript · {}", t.run_id))
            .width(560.).max_height(640.)
            .on_close(move |_, _, cx| v_cl.update(cx, |this, cx| { this.state.run_transcript = None; cx.notify(); }))
            .body(body);
        if has_prev {
            shell = shell.footer_action(btn(theme, "transcript-prev", "Previous page").ghost().on_click(move |_, _, cx| {
                v_pr.update(cx, |this, cx| if let Some(a) = this.state.run_transcript_prev_action() { this.dispatch(a, cx); });
            }));
        }
        if has_next {
            shell = shell.footer_action(btn(theme, "transcript-next", "Next page").ghost().on_click(move |_, _, cx| {
                v_nx.update(cx, |this, cx| if let Some(a) = this.state.run_transcript_next_action() { this.dispatch(a, cx); });
            }));
        }
        shell.footer_action(btn(theme, "transcript-continue", "Continue in chat").primary().on_click(move |_, _, cx| {
            let id = run_id.clone();
            v_co.update(cx, |this, cx| match this.state.continue_run_action(&id) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
        })).into_any_element()
    }

    pub(super) fn render_takeover_modal(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(draft) = self.state.takeover.clone() else { return div().into_any_element(); };
        let bots = self.state.snapshot.bots.clone();
        let mut bot_row = h_stack(4.).flex_wrap();
        for b in bots {
            let (bid, v_b) = (b.id.clone(), cx.entity().clone());
            bot_row = bot_row.child(
                btn(theme, SharedString::from(format!("takeover-bot-{}", b.id)), b.name)
                    .kind(if draft.bot_id == b.id { ButtonKind::Primary } else { ButtonKind::Ghost }).sm()
                    .on_click(move |_, _, cx| { let id = bid.clone(); v_b.update(cx, |this, cx| { if let Some(t) = this.state.takeover.as_mut() { t.bot_id = id; } cx.notify(); }); }),
            );
        }
        let (v_fr, v_cl1, v_cl2, v_ok) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let body = v_stack(10.)
            .child(FormField::new(theme, "TARGET BOT").child(bot_row))
            .child(FormField::new(theme, "PROJECT PATH").child(text_input(theme, &self.inputs.takeover_path)))
            .child(FormField::new(theme, "GOAL").child(text_area(theme, &self.inputs.takeover_goal)))
            .child(toggle_switch(theme, "takeover-fresh", draft.fresh, "Start a fresh thread for this handoff").on_click(move |_, _, cx| {
                v_fr.update(cx, |this, cx| { if let Some(t) = this.state.takeover.as_mut() { t.fresh = !t.fresh; } cx.notify(); });
            }));
        ModalShell::new(theme, "bots-takeover-modal", "Hand project to Bot")
            .width(560.)
            .on_close(move |_, _, cx| v_cl1.update(cx, |this, cx| { this.state.takeover = None; cx.notify(); }))
            .body(body)
            .footer_action(btn(theme, "takeover-cancel", "Cancel").ghost().on_click(move |_, _, cx| v_cl2.update(cx, |this, cx| { this.state.takeover = None; cx.notify(); })))
            .footer_action(btn(theme, "takeover-submit", "Hand to Bot").primary().on_click(move |_, _, cx| {
                v_ok.update(cx, |this, cx| {
                    if let Some(t) = this.state.takeover.as_mut() {
                        t.project_path = this.inputs.takeover_path.read(cx).value().to_string();
                        t.goal = this.inputs.takeover_goal.read(cx).value().to_string();
                    }
                    if let Err(e) = this.submit_takeover(cx) { this.fail(e, cx); }
                });
            }))
            .into_any_element()
    }

    pub(super) fn render_import_modal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let discovered = self.state.import.discovered.clone();
        let (v_disc, v_ins, v_imp, v_mem, v_cl) = (
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
        );
        let mut body = v_stack(10.).id("import-modal-body").max_h(px(520.)).overflow_y_scroll()
            .child(
                h_stack(6.)
                    .child(btn(theme, "import-discover", "Discover local sources").primary().sm().on_click(move |_, _, cx| {
                        v_disc.update(cx, |this, cx| this.dispatch(BotsAction::ImportDiscoverExternal, cx));
                    }))
                    .child(text_block(format!("{} discovered", discovered.len()), theme.type_scale.micro, theme.fg_faint.to_hsla())),
            );
        if discovered.is_empty() {
            body = body.child(text_block("No local external bots discovered. You can also import a .mtbot.zip archive below.", theme.type_scale.small, theme.fg_faint.to_hsla()));
        }
        for s in discovered {
            let (path, app, v_is) = (s.source_path.clone(), s.app, cx.entity().clone());
            let app_lbl = match app { ExternalBotApp::OpenClaw => "OpenClaw", ExternalBotApp::Hermes => "Hermes" };
            body = body.child(
                Card::new(theme).padding(10.).gap(4.)
                    .child(text_block(format!("{} · {app_lbl}", s.name), theme.type_scale.small, theme.fg.to_hsla()))
                    .child(text_block(format!("role: {} · soul={} memory={} skills={}", s.role.as_deref().unwrap_or("—"), s.has_soul, s.has_memory, s.skill_names.len()), theme.type_scale.micro, theme.fg_faint.to_hsla()))
                    .child(
                        h_stack(6.).justify_between()
                            .child(text_block(s.source_path, theme.type_scale.micro, theme.fg_faint.to_hsla()))
                            .child(btn(theme, SharedString::from(format!("import-src-{}", s.id)), "Import").sm().on_click(move |_, _, cx| {
                                let p = path.clone();
                                v_is.update(cx, |this, cx| {
                                    let name = this.inputs.import_name.read(cx).value().to_string();
                                    match this.state.import_external_action(app, &p, &name) {
                                        Ok(a) => { this.state.import.open = false; this.dispatch(a, cx); }
                                        Err(e) => this.fail(e, cx),
                                    }
                                });
                            })),
                    ),
            );
        }
        body = body
            .child(FormField::new(theme, "ARCHIVE (.mtbot.zip) OR SOURCE PATH").child(text_input(theme, &self.inputs.import_path)))
            .child(FormField::new(theme, "NAME OVERRIDE (OPTIONAL)").child(text_input(theme, &self.inputs.import_name)))
            .child(toggle_switch(theme, "import-memory-toggle", self.state.import.import_memory, "Import MEMORY.md & daily notes").on_click(move |_, _, cx| {
                v_mem.update(cx, |this, cx| { this.state.import.import_memory = !this.state.import.import_memory; cx.notify(); });
            }));
        if let Some(insp) = &self.state.import.archive_inspect {
            body = body.child(Callout::new(theme, Tone::Neutral, format!("Archive: {} · {} skills · {} tools · memory={}", insp.manifest.name, insp.skills.len(), insp.tools.len(), insp.has_memory)));
        }
        ModalShell::new(theme, "bots-import-modal", "Import Bot")
            .width(560.).max_height(660.)
            .on_close(move |_, _, cx| v_cl.update(cx, |this, cx| { this.state.import.open = false; cx.notify(); }))
            .body(body)
            .footer_action(btn(theme, "archive-inspect", "Inspect archive").ghost().on_click(move |_, _, cx| {
                v_ins.update(cx, |this, cx| {
                    let p = this.inputs.import_path.read(cx).value().to_string();
                    if p.trim().is_empty() { this.fail("Archive path is required.".into(), cx); return; }
                    this.dispatch(BotsAction::ArchiveInspect { zip_path: p.trim().into() }, cx);
                });
            }))
            .footer_action(btn(theme, "archive-import", "Import archive").primary().on_click(move |_, _, cx| {
                v_imp.update(cx, |this, cx| {
                    let p = this.inputs.import_path.read(cx).value().to_string();
                    this.state.import.name_override = this.inputs.import_name.read(cx).value().to_string();
                    match this.state.archive_import_action(&p) {
                        Ok(a) => { this.state.import.open = false; this.dispatch(a, cx); }
                        Err(e) => this.fail(e, cx),
                    }
                });
            }))
            .into_any_element()
    }

    pub(super) fn render_export_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else { return div().into_any_element(); };
        if self.inputs.archive_export_path.read(cx).value().trim().is_empty() {
            let def = self.state.default_export_path(&bot);
            self.set_input_value(self.inputs.archive_export_path.clone(), def, window, cx);
        }
        let (v_mem, v_sc, v_ex, v_cl, bid) = (
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), bot.id.clone(),
        );
        let mut body = v_stack(10.)
            .child(FormField::new(theme, "DESTINATION (.mtbot.zip)").child(text_input(theme, &self.inputs.archive_export_path)))
            .child(FormField::new(theme, "SETUP NOTE (OPTIONAL)").child(text_area(theme, &self.inputs.archive_export_note)))
            .child(toggle_switch(theme, "export-include-memory", self.state.archive_export.include_memory, "Include MEMORY.md & daily notes").on_click(move |_, _, cx| {
                v_mem.update(cx, |this, cx| { this.state.archive_export.include_memory = !this.state.archive_export.include_memory; this.state.export_scan = None; cx.notify(); });
            }));
        if let Some(scan) = &self.state.export_scan {
            let msg = if scan.clean {
                format!("Secret scan clean · {} entries ready.", scan.entry_names.len())
            } else {
                format!("Secret scan found {} issue(s) — redact before exporting.", scan.findings.len())
            };
            body = body.child(Callout::new(theme, if scan.clean { Tone::Ok } else { Tone::Danger }, msg));
        }
        ModalShell::new(theme, "bots-export-modal", format!("Export {}", bot.name))
            .width(520.)
            .on_close(move |_, _, cx| v_cl.update(cx, |this, cx| { this.state.export_open = false; cx.notify(); }))
            .body(body)
            .footer_action(btn(theme, "export-scan", "Scan for secrets").secondary().on_click(move |_, _, cx| {
                let id = bid.clone();
                v_sc.update(cx, |this, cx| { let a = this.state.archive_export_scan_action(&id); this.dispatch(a, cx); });
            }))
            .footer_action(btn(theme, "export-run", "Export archive").primary().on_click(move |_, _, cx| {
                v_ex.update(cx, |this, cx| {
                    this.state.archive_export.dest_path = this.inputs.archive_export_path.read(cx).value().to_string();
                    this.state.archive_export.setup_note = this.inputs.archive_export_note.read(cx).value().to_string();
                    match this.state.archive_export_action() {
                        Ok(a) => { this.state.export_open = false; this.dispatch(a, cx); }
                        Err(e) => this.fail(e, cx),
                    }
                });
            }))
            .into_any_element()
    }
}
