//! Create-bot modal renderer for [`BotsView`] built on `mt_gpui_ui::ModalShell`.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, ClickEvent, Context, ExternalPaths, IntoElement, SharedString, Window};
use gpui_kit::assets::IconName;
use mt_gpui_ui::{h_stack, v_stack, ButtonKind, Callout, FormField, ModalShell, PillBadge, SectionHead, Tone};
use mt_plugin_bots::types::BotAgent;

use crate::chrome::{btn, icon_px, text_area, text_input, toggle_switch};
use crate::forms::{
    effort_label, next_effort_for_agent, next_permission, permission_label, resolve_avatar_input,
};
use crate::model::{format_schedule_label, pickable_mascot_ids};
use crate::view::{accent_hsla, text_block, BotsView};

use super::{
    avatar_clipboard_payload, looks_like_avatar_image_path, pick_avatar_file,
    AvatarClipboardPayload, ACCENT_COLORS, AVATAR_EMOJIS,
};

impl BotsView {
    pub(super) fn render_create_modal(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let draft = self.state.create_draft.clone();
        let templates = self.state.snapshot.templates.clone();
        let known_projects = self.state.known_projects.clone();
        let active_tpl = draft.template_id.as_ref().and_then(|id| templates.iter().find(|t| &t.id == id)).cloned();
        let category = draft.template_category.clone();
        let avatar = self.avatar(
            if draft.name.trim().is_empty() { "Bot" } else { &draft.name },
            &draft.avatar,
            draft.accent_color,
            44.,
        );

        let mut body = v_stack(12.)
            .id("create-modal-body").max_h(px(540.)).overflow_y_scroll()
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                if let Some(p) = paths.paths().first().filter(|p| looks_like_avatar_image_path(p)) {
                    this.apply_create_avatar_path(p.clone(), cx);
                }
            }));

        // Template categories
        let mut cats: Vec<(String, String)> = vec![("all".into(), "All".into())];
        for t in &templates {
            let c = t.category.trim();
            if !c.is_empty() && !cats.iter().any(|(id, _)| id == c) { cats.push((c.into(), c.into())); }
        }
        let mut cat_row = h_stack(4.).flex_wrap();
        for (id, label) in cats {
            let (id_c, v_c) = (id.clone(), cx.entity().clone());
            cat_row = cat_row.child(
                btn(theme, SharedString::from(format!("create-cat-{id}")), label)
                    .kind(if category == id { ButtonKind::Primary } else { ButtonKind::Ghost }).sm()
                    .on_click(move |_, _, cx| { let id = id_c.clone(); v_c.update(cx, |this, cx| { this.state.create_draft.template_category = id; cx.notify(); }); }),
            );
        }
        body = body.child(cat_row);

        // Template buttons
        let v_blk = cx.entity().clone();
        let mut tpl_row = h_stack(4.).flex_wrap().child(
            btn(theme, "create-template-blank", "Blank setup").ghost().sm().on_click(move |_, w, cx| {
                v_blk.update(cx, |this, cx| {
                    this.state.create_draft.clear_template();
                    this.state.create_avatar_status = None;
                    this.state.create_avatar_error = false;
                    this.state.create_avatar_undo = None;
                    this.set_input_value(this.inputs.create_name.clone(), String::new(), w, cx);
                    this.set_input_value(this.inputs.create_role.clone(), String::new(), w, cx);
                    cx.notify();
                });
            }),
        );
        for tpl in templates.iter().filter(|t| category == "all" || t.category == category) {
            let (tc, v_t) = (tpl.clone(), cx.entity().clone());
            let sel = draft.template_id.as_deref() == Some(tpl.id.as_str());
            let label = if tpl.suggested_automations.is_empty() {
                tpl.name.clone()
            } else {
                format!("{} · {} suggested automation(s)", tpl.name, tpl.suggested_automations.len())
            };
            tpl_row = tpl_row.child(
                btn(theme, SharedString::from(format!("create-template-{}", tpl.id)), label)
                    .kind(if sel { ButtonKind::Primary } else { ButtonKind::Ghost }).sm()
                    .on_click(move |_, w, cx| {
                        let t = tc.clone();
                        v_t.update(cx, |this, cx| {
                            this.state.create_draft.apply_template(&t);
                            this.sync_create_inputs(w, cx);
                            cx.notify();
                        });
                    }),
            );
        }
        body = body.child(tpl_row);

        // Avatar & Accent picker
        let pool = pickable_mascot_ids();
        let next_mascot = {
            let idx = pool.iter().position(|m| draft.avatar == crate::model::mascot_avatar(m)).map(|i| (i + 1) % pool.len()).unwrap_or(0);
            crate::model::mascot_avatar(pool[idx])
        };
        let next_emoji = AVATAR_EMOJIS.iter().position(|e| *e == draft.avatar).map(|i| AVATAR_EMOJIS[(i + 1) % AVATAR_EMOJIS.len()]).unwrap_or(AVATAR_EMOJIS[0]);
        let (v_m, v_e, v_u, v_p, v_un, v_rm, v_ap) = (
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
            cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone(),
        );
        let mut av_btns = h_stack(4.).flex_wrap()
            .child(btn(theme, "create-avatar-mascot", "Next mascot").ghost().sm().on_click(move |_, _, cx| {
                let next = next_mascot.clone();
                v_m.update(cx, |this, cx| { this.state.create_draft.avatar = next; this.state.create_avatar_status = None; this.state.create_avatar_error = false; cx.notify(); });
            }))
            .child(btn(theme, "create-avatar-emoji", format!("Emoji {next_emoji}")).ghost().sm().on_click(move |_, _, cx| {
                v_e.update(cx, |this, cx| { this.state.create_draft.avatar = next_emoji.into(); this.state.create_avatar_status = None; this.state.create_avatar_error = false; cx.notify(); });
            }))
            .child(btn(theme, "create-avatar-upload", "Upload…").ghost().sm().on_click(move |_, _, cx| {
                if let Some(path) = pick_avatar_file() { v_u.update(cx, |this, cx| this.apply_create_avatar_path(path, cx)); }
            }))
            .child(btn(theme, "create-avatar-paste", "Paste image").ghost().sm().on_click(move |_, _, cx| {
                let payload = cx.read_from_clipboard().and_then(|item| avatar_clipboard_payload(&item));
                v_p.update(cx, |this, cx| match payload {
                    Some(AvatarClipboardPayload::Bytes(b)) => { this.state.apply_create_avatar_upload(crate::model::crop_avatar_bytes(&b)); cx.notify(); }
                    Some(AvatarClipboardPayload::Path(p)) => this.apply_create_avatar_path(p, cx),
                    None => { this.state.apply_create_avatar_upload(Err("Clipboard has no image.".into())); cx.notify(); }
                });
            }));
        if self.state.create_avatar_undo.is_some() {
            av_btns = av_btns.child(btn(theme, "create-avatar-undo", "Undo").ghost().sm().on_click(move |_, _, cx| v_un.update(cx, |this, cx| { this.state.undo_create_avatar(); cx.notify(); })));
        }
        if draft.avatar.starts_with("data:image/") {
            av_btns = av_btns.child(btn(theme, "create-avatar-remove", "Remove").ghost().sm().on_click(move |_, _, cx| v_rm.update(cx, |this, cx| { this.state.remove_create_avatar(); cx.notify(); })));
        }

        let mut accents = h_stack(5.).flex_wrap();
        for (c, lbl) in ACCENT_COLORS {
            let v_ac = cx.entity().clone();
            let sel = draft.accent_color == c;
            accents = accents.child(
                div()
                    .id(SharedString::from(format!("create-accent-{lbl}")))
                    .size(px(18.)).rounded_full().bg(accent_hsla(c)).cursor_pointer()
                    .border_2().border_color(if sel { theme.fg.to_hsla() } else { gpui::transparent_black() })
                    .on_click(move |_, _, cx| v_ac.update(cx, |this, cx| { this.state.create_draft.accent_color = c; cx.notify(); })),
            );
        }

        let mut av_box = v_stack(6.)
            .child(h_stack(10.).child(avatar).child(v_stack(4.).flex_1().child(av_btns).child(accents)))
            .child(
                h_stack(6.)
                    .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.create_avatar_custom)))
                    .child(btn(theme, "create-avatar-apply", "Apply").ghost().sm().on_click(move |_, _, cx| {
                        v_ap.update(cx, |this, cx| {
                            let raw = this.inputs.create_avatar_custom.read(cx).value().to_string();
                            match resolve_avatar_input(&raw) {
                                Ok(v) => { this.state.create_draft.avatar = v; this.state.create_avatar_status = Some("Avatar updated".into()); this.state.create_avatar_error = false; cx.notify(); }
                                Err(e) => { this.state.create_avatar_status = Some(e); this.state.create_avatar_error = true; cx.notify(); }
                            }
                        });
                    })),
            );
        if let Some(st) = &self.state.create_avatar_status {
            av_box = av_box.child(Callout::new(theme, if self.state.create_avatar_error { Tone::Danger } else { Tone::Ok }, st.clone()));
        }
        body = body.child(FormField::new(theme, "AVATAR & ACCENT").child(av_box));

        // Identity & runtime fields
        let agent_lbl = match draft.agent { BotAgent::Pi => "Pi", BotAgent::Claude => "Claude", BotAgent::Codex => "Codex" };
        let (v_ag, v_ef, v_pm) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let no_agents = self.state.available_agents.is_empty();
        body = body
            .child(FormField::new(theme, "NAME").required(true).child(text_input(theme, &self.inputs.create_name)))
            .child(FormField::new(theme, "ROLE").child(text_input(theme, &self.inputs.create_role)))
            .child(
                FormField::new(theme, "RUNTIME").child(
                    h_stack(6.).flex_wrap()
                        .child(btn(theme, "create-agent", if no_agents { "Agent: none (no agent CLI found)".into() } else { format!("Agent: {agent_lbl}") }).ghost().sm().on_click(move |_, _, cx| {
                            v_ag.update(cx, |this, cx| {
                                let av = this.state.available_agents.clone();
                                if av.is_empty() { return; }
                                let pos = av.iter().position(|a| *a == this.state.create_draft.agent).map(|i| (i + 1) % av.len()).unwrap_or(0);
                                this.state.create_draft.agent = av[pos];
                                cx.notify();
                            });
                        }))
                        .child(btn(theme, "create-effort", format!("Effort: {}", effort_label(&draft.effort))).ghost().sm().on_click(move |_, _, cx| {
                            v_ef.update(cx, |this, cx| {
                                this.state.create_draft.effort = next_effort_for_agent(this.state.create_draft.agent, &this.state.create_draft.effort).into();
                                cx.notify();
                            });
                        }))
                        .child(btn(theme, "create-permission", format!("Permission: {}", permission_label(&draft.permission))).ghost().sm().on_click(move |_, _, cx| {
                            v_pm.update(cx, |this, cx| {
                                this.state.create_draft.permission = next_permission(&this.state.create_draft.permission).into();
                                cx.notify();
                            });
                        })),
                ),
            )
            .child(
                h_stack(8.).flex_wrap()
                    .child(div().flex_1().min_w(px(160.)).child(FormField::new(theme, "PROVIDER").child(text_input(theme, &self.inputs.create_provider))))
                    .child(div().flex_1().min_w(px(160.)).child(FormField::new(theme, "MODEL").child(text_input(theme, &self.inputs.create_model)))),
            )
            .child(FormField::new(theme, "WORKSPACE PURPOSE").child(text_area(theme, &self.inputs.create_purpose)));

        // Linked projects checklist
        let mut linked = v_stack(4.).child(SectionHead::new(theme, "Linked projects").icon(icon_px(IconName::FolderOpen, 14.)).count(draft.linked_projects.len()));
        if known_projects.is_empty() {
            linked = linked.child(text_block("No projects in your workspace yet. You can link projects later in Profile & Memory.", theme.type_scale.micro, theme.fg_faint.to_hsla()));
        } else {
            let hover_bg = theme.row_hover.to_hsla();
            for p in &known_projects {
                let checked = draft.is_linked_project(p);
                let pc = p.clone();
                linked = linked.child(
                    h_stack(6.)
                        .id(SharedString::from(format!("create-linked-project-{}", p.project_id)))
                        .px(px(6.)).py(px(4.)).rounded(px(theme.metrics.radius)).cursor_pointer()
                        .when(checked, |d| d.bg(theme.accent_wash_weak.to_hsla()))
                        .when(!checked, |d| d.hover(move |s| s.bg(hover_bg)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.state.create_draft.toggle_linked_project(&pc);
                            cx.notify();
                        }))
                        .child(text_block(if checked { "[x]" } else { "[ ]" }, theme.type_scale.micro, if checked { theme.accent } else { theme.fg_faint }.to_hsla()))
                        .child(text_block(p.name.clone(), theme.type_scale.small, theme.fg.to_hsla())),
                );
            }
        }
        body = body.child(linked);

        // Suggested automations checklist
        if let Some(tpl) = active_tpl.filter(|t| !t.suggested_automations.is_empty()) {
            let (sel_n, total) = draft.suggested_count(&templates);
            let (v_all, v_clr) = (cx.entity().clone(), cx.entity().clone());
            let mut sug = v_stack(6.).child(
                h_stack(6.).justify_between()
                    .child(h_stack(4.).child(SectionHead::new(theme, "Suggested automations")).child(PillBadge::new(theme, format!("{sel_n} / {total} selected"), Tone::Accent)))
                    .child(
                        h_stack(4.)
                            .child(btn(theme, "create-suggest-select-all", "Select all").ghost().sm().disabled(sel_n == total).on_click(move |_, _, cx| {
                                v_all.update(cx, |this, cx| { let t = this.state.snapshot.templates.clone(); this.state.create_draft.select_all_suggested(&t); cx.notify(); });
                            }))
                            .child(btn(theme, "create-suggest-clear", "Clear").ghost().sm().disabled(sel_n == 0).on_click(move |_, _, cx| {
                                v_clr.update(cx, |this, cx| { let t = this.state.snapshot.templates.clone(); this.state.create_draft.clear_all_suggested(&t); cx.notify(); });
                            })),
                    ),
            );
            for (idx, auto) in tpl.suggested_automations.iter().enumerate() {
                let checked = draft.is_suggested_selected(&templates, idx);
                let sched = format!("{} · {}", format_schedule_label(auto.schedule_kind, &auto.schedule_expr), auto.schedule_expr);
                sug = sug.child(
                    v_stack(2.)
                        .id(SharedString::from(format!("create-suggest-{idx}")))
                        .p(px(6.)).rounded(px(theme.metrics.radius)).border_1()
                        .border_color(if checked { theme.accent } else { theme.rule }.to_hsla())
                        .when(checked, |d| d.bg(theme.accent_wash_weak.to_hsla()))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let t = this.state.snapshot.templates.clone();
                            this.state.create_draft.toggle_suggested(&t, idx);
                            cx.notify();
                        }))
                        .child(
                            h_stack(5.)
                                .child(text_block(if checked { "[x]" } else { "[ ]" }, theme.type_scale.micro, if checked { theme.accent } else { theme.fg_faint }.to_hsla()))
                                .child(text_block(auto.title.clone(), theme.type_scale.small, theme.fg.to_hsla())),
                        )
                        .child(text_block(sched, theme.type_scale.micro, theme.fg_faint.to_hsla())),
                );
            }
            body = body.child(sug);
        }

        // Enable nightly memory tidy-up toggle
        let v_tidy = cx.entity().clone();
        body = body.child(
            toggle_switch(theme, "create-tidy-up", draft.enable_tidy_up, "Enable Nightly Memory Tidy-up").on_click(move |_, _, cx| {
                v_tidy.update(cx, |this, cx| { this.state.create_draft.enable_tidy_up = !this.state.create_draft.enable_tidy_up; cx.notify(); });
            }),
        );

        let (v_cl1, v_cl2, v_sub) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        ModalShell::new(theme, "bots-create-modal", "Create a Bot")
            .subtitle("Configure a local workspace agent with persistent memory, work items, and scheduled automations.")
            .width(620.)
            .max_height(680.)
            .on_close(move |_, _, cx| v_cl1.update(cx, |this, cx| { this.state.create_open = false; cx.notify(); }))
            .body(body)
            .footer_action(btn(theme, "create-cancel", "Cancel").ghost().on_click(move |_, _, cx| {
                v_cl2.update(cx, |this, cx| { this.state.create_open = false; cx.notify(); });
            }))
            .footer_action(btn(theme, "create-submit", "Create bot").primary().disabled(no_agents).on_click(move |_, _, cx| {
                v_sub.update(cx, |this, cx| {
                    this.state.create_draft.name = this.inputs.create_name.read(cx).value().to_string();
                    this.state.create_draft.role = this.inputs.create_role.read(cx).value().to_string();
                    this.state.create_draft.provider = this.inputs.create_provider.read(cx).value().to_string();
                    this.state.create_draft.model = this.inputs.create_model.read(cx).value().to_string();
                    this.state.create_draft.workspace_purpose = this.inputs.create_purpose.read(cx).value().to_string();
                    match this.state.submit_create_action() {
                        Ok(action) => {
                            let templates = this.state.snapshot.templates.clone();
                            this.pending_post_create_automations = this.state.create_draft.pending_suggested_automations(&templates);
                            this.pending_post_create_tidy_up = this.state.create_draft.enable_tidy_up;
                            this.state.close_create_modal();
                            this.dispatch(action, cx);
                        }
                        Err(e) => this.fail(e, cx),
                    }
                });
            }))
            .into_any_element()
    }
}
