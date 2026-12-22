//! MCP servers and Skills tab renderers for [`BotsView`] built on `mt_gpui_ui`.

use gpui::prelude::*;
use gpui::{div, px, AnyElement, Context, FontWeight, IntoElement, SharedString, Window};
use gpui_kit::assets::IconName;
use mt_gpui_ui::{
    h_stack, v_stack, Callout, Card, EllipsisLine, EmptyState, FormField, Hairline, InsetRow,
    PageBody, PageHeader, PillBadge, SectionHead, SegmentedControl, SegmentedOption, StatusDot,
    Tone,
};
use mt_plugin_bots::mcp_tools::BotMcpTransport;
use mt_plugin_bots::skills_manage::BotSkillScope;

use crate::actions::BotsAction;
use crate::chrome::{
    btn, clamp_text, icon_line, icon_line_tip, icon_px, text_area, text_input, toggle_switch,
};
use crate::model::{
    build_default_skill_markdown, describe_agent_mcp_injection, detect_mcp_tool_conflicts,
    parse_key_value_lines, slugify_skill_name, validate_mcp_form, McpFormDraft, MASKED_SECRET,
    MCP_SERVER_PRESETS,
};
use crate::state::SkillFormDraft;
use crate::view::{render_markdown, text_block, transport_label_for, BotsView};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SkillScopeTab { All, Bot, Project, Global }

impl SkillScopeTab {
    fn from_opt(s: Option<BotSkillScope>) -> Self {
        match s { None => Self::All, Some(BotSkillScope::Bot) => Self::Bot, Some(BotSkillScope::Project) => Self::Project, Some(BotSkillScope::Global) => Self::Global }
    }
    fn to_opt(self) -> Option<BotSkillScope> {
        match self { Self::All => None, Self::Bot => Some(BotSkillScope::Bot), Self::Project => Some(BotSkillScope::Project), Self::Global => Some(BotSkillScope::Global) }
    }
}

impl BotsView {
    // ------------------------------------------------------------- MCP tools

    pub(crate) fn render_mcp_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else {
            return text_block("No bot selected.", theme.type_scale.small, theme.fg_faint.to_hsla());
        };
        let transport_label = transport_label_for(self.state.mcp_form.transport);
        let injection = describe_agent_mcp_injection(bot.agent.as_str());
        let conflicts = detect_mcp_tool_conflicts(&self.state.mcp_servers);
        let servers = self.state.mcp_servers.clone();
        let enabled_count = servers.iter().filter(|s| s.enabled).count();

        let v_disc = cx.entity().clone();
        let header = PageHeader::new(theme, "MCP tools")
            .count(servers.len())
            .subtitle(format!("{enabled_count} enabled · {}", injection.headline))
            .action(btn(theme, "mcp-discover-local", "Discover local").ghost().sm().on_click(move |_, _, cx| {
                v_disc.update(cx, |this, cx| { let a = this.state.mcp_discover_action(); this.dispatch(a, cx); });
            }));

        let mut sections: Vec<AnyElement> = vec![
            Card::new(theme)
                .child(SectionHead::new(theme, "Agent injection").icon(icon_px(IconName::Cpu, 14.)))
                .child(clamp_text(injection.detail, theme.type_scale.small, theme.fg_dim.to_hsla(), 3))
                .into_any_element(),
        ];

        // Connected servers list
        let mut list = v_stack(10.).child(SectionHead::new(theme, "Connected servers").count(servers.len()));
        if servers.is_empty() {
            list = list.child(EmptyState::new(theme, "No MCP servers yet", "Discover local Claude/Codex servers, or add one with the form below.").icon(icon_px(IconName::Plug, 22.)));
        }
        for server in servers {
            let name = server.name.clone();
            let edit_draft = McpFormDraft {
                name: server.name.clone(), transport: server.transport,
                url: server.url.clone().unwrap_or_default(),
                command: server.command.clone().unwrap_or_default(),
                args: server.args.join(" "), enabled: server.enabled, ..Default::default()
            };
            let target = match server.transport {
                BotMcpTransport::Http => server.url.clone().unwrap_or_default(),
                BotMcpTransport::Stdio => format!("{} {}", server.command.clone().unwrap_or_default(), server.args.join(" ")).trim().to_string(),
            };
            let (bid_t, bid_d, name_t, name_d) = (bot.id.clone(), bot.id.clone(), name.clone(), name.clone());
            let (v_t, v_ed, v_del) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
            let mut card = Card::new(theme)
                .child(
                    h_stack(10.).justify_between()
                        .child(
                            h_stack(7.).flex_1().min_w_0()
                                .child(StatusDot::new(if server.enabled { theme.ok } else { theme.fg_faint }.to_hsla()))
                                .child(div().flex_1().min_w_0().child(EllipsisLine::new(name.clone(), theme.type_scale.base_md, theme.fg.to_hsla()).semibold()))
                                .child(PillBadge::new(theme, transport_label_for(server.transport), Tone::Neutral))
                                .child(PillBadge::new(theme, if server.enabled { "Enabled" } else { "Paused" }, if server.enabled { Tone::Ok } else { Tone::Neutral })),
                        )
                        .child(
                            h_stack(5.).flex_none()
                                .child(btn(theme, SharedString::from(format!("mcp-test-{name}")), "Test").ghost().sm().on_click(move |_, _, cx| {
                                    let (bid, n) = (bid_t.clone(), name_t.clone());
                                    v_t.update(cx, |this, cx| this.dispatch(BotsAction::McpTest { bot_id: bid, name: n }, cx));
                                }))
                                .child(btn(theme, SharedString::from(format!("mcp-edit-{name}")), "Edit").ghost().sm().on_click(move |_, w, cx| {
                                    let d = edit_draft.clone();
                                    v_ed.update(cx, |this, cx| {
                                        this.state.mcp_form = d.clone();
                                        this.set_input_value(this.inputs.mcp_name.clone(), d.name, w, cx);
                                        this.set_input_value(this.inputs.mcp_url.clone(), d.url, w, cx);
                                        this.set_input_value(this.inputs.mcp_command.clone(), d.command, w, cx);
                                        this.set_input_value(this.inputs.mcp_args.clone(), d.args, w, cx);
                                        cx.notify();
                                    });
                                }))
                                .child(btn(theme, SharedString::from(format!("mcp-del-{name}")), "Delete").danger().sm().on_click(move |_, _, cx| {
                                    let (bid, n) = (bid_d.clone(), name_d.clone());
                                    v_del.update(cx, |this, cx| this.dispatch(BotsAction::McpDelete { bot_id: bid, name: n }, cx));
                                })),
                        ),
                );
            if !target.is_empty() {
                card = card.child(icon_line_tip(theme, SharedString::from(format!("mcp-target-{name}")), IconName::Terminal, target));
            }
            if let Some(warn) = conflicts.get(&name) {
                card = card.child(Callout::new(theme, Tone::Warn, warn.clone()).icon(icon_px(IconName::TriangleAlert, 13.)));
            }
            for key in server.header_names.iter().chain(server.env_names.iter()) {
                let (s_clone, k_clone, v_rm) = (server.clone(), key.clone(), cx.entity().clone());
                card = card.child(
                    InsetRow::new(theme).horizontal()
                        .child(EllipsisLine::new(format!("{key}: {MASKED_SECRET}"), theme.type_scale.micro, theme.fg_dim.to_hsla()))
                        .child(btn(theme, SharedString::from(format!("mcp-rm-secret-{name}-{key}")), "Remove secret").ghost().sm().on_click(move |_, _, cx| {
                            let (s, k) = (s_clone.clone(), k_clone.clone());
                            v_rm.update(cx, |this, cx| match this.state.mcp_secret_row_action(&s, &k) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                        })),
                );
            }
            list = list.child(card);
        }
        if let Some(res) = self.state.mcp_test.clone() {
            list = list.child(Callout::new(theme, if res.ok { Tone::Ok } else { Tone::Danger }, format!("{}: {} ({} ms)", res.server_name, res.message, res.latency_ms)).icon(icon_px(if res.ok { IconName::CircleCheck } else { IconName::TriangleAlert }, 13.)));
        }
        sections.push(list.into_any_element());

        // Discover local & JSON import card
        let v_prev = cx.entity().clone();
        let mut discover = Card::new(theme)
            .gap(10.)
            .child(SectionHead::new(theme, "Discover & Import").icon(icon_px(IconName::Import, 14.)));
        for cand in self.state.mcp_discover.clone() {
            let (c_clone, v_ic) = (cand.clone(), cx.entity().clone());
            discover = discover.child(
                InsetRow::new(theme).horizontal()
                    .child(
                        v_stack(2.).flex_1().min_w_0()
                            .child(EllipsisLine::new(format!("{} · {}", cand.name, transport_label_for(cand.transport)), theme.type_scale.small, theme.fg.to_hsla()).weight(FontWeight::MEDIUM))
                            .child(EllipsisLine::new(format!("{} · {}", cand.source_app, cand.source_path), theme.type_scale.micro, theme.fg_faint.to_hsla())),
                    )
                    .child(btn(theme, SharedString::from(format!("mcp-cand-{}", cand.name)), "Import").sm().on_click(move |_, _, cx| {
                        let c = c_clone.clone();
                        v_ic.update(cx, |this, cx| match this.state.mcp_import_candidate_action(&c) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                    })),
            );
        }
        discover = discover
            .child(FormField::new(theme, "PASTE MCP JSON").child(text_area(theme, &self.inputs.mcp_import_raw)))
            .child(
                h_stack(6.).justify_end().child(btn(theme, "mcp-import-preview", "Preview JSON").secondary().sm().on_click(move |_, _, cx| {
                    v_prev.update(cx, |this, cx| { this.state.mcp_import_raw = this.inputs.mcp_import_raw.read(cx).value().to_string(); cx.notify(); });
                })),
            );
        let preview = self.state.mcp_import_preview();
        if !self.state.mcp_import_raw.trim().is_empty() {
            if let Some(err) = &preview.error {
                discover = discover.child(Callout::new(theme, Tone::Danger, format!("Import error: {err}")).icon(icon_px(IconName::TriangleAlert, 13.)));
            }
            for w in &preview.warnings {
                discover = discover.child(Callout::new(theme, Tone::Warn, w.clone()).icon(icon_px(IconName::TriangleAlert, 13.)));
            }
            for server in preview.servers.clone() {
                let (s_clone, v_ia) = (server.clone(), cx.entity().clone());
                let keys: Vec<String> = server.headers.keys().chain(server.env.keys()).cloned().collect();
                let secrets_line = if keys.is_empty() { "No secrets in config".into() }
                    else { format!("Secrets (masked): {}", keys.iter().map(|k| format!("{k}: {MASKED_SECRET}")).collect::<Vec<_>>().join(", ")) };
                discover = discover.child(
                    InsetRow::new(theme).horizontal()
                        .child(
                            v_stack(2.).flex_1().min_w_0()
                                .child(EllipsisLine::new(format!("{} · {}", server.name, transport_label_for(server.transport)), theme.type_scale.small, theme.fg.to_hsla()).weight(FontWeight::MEDIUM))
                                .child(text_block(secrets_line, theme.type_scale.micro, theme.fg_faint.to_hsla())),
                        )
                        .child(btn(theme, SharedString::from(format!("mcp-import-apply-{}", server.name)), "Import").sm().on_click(move |_, _, cx| {
                            let s = s_clone.clone();
                            v_ia.update(cx, |this, cx| match this.state.mcp_import_apply_action(&s) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                        })),
                );
            }
        }
        sections.push(discover.into_any_element());

        // Add / edit MCP server form
        let mut presets = h_stack(5.).flex_wrap();
        for p in &MCP_SERVER_PRESETS {
            let d = McpFormDraft {
                name: p.name.into(), transport: p.transport, url: p.url.unwrap_or("").into(),
                command: p.command.unwrap_or("").into(), args: p.args.join(" "), enabled: true, ..Default::default()
            };
            let v_pr = cx.entity().clone();
            presets = presets.child(btn(theme, SharedString::from(format!("mcp-preset-{}", p.id)), p.label).ghost().sm().on_click(move |_, w, cx| {
                let d = d.clone();
                v_pr.update(cx, |this, cx| {
                    this.state.mcp_form = d.clone();
                    this.set_input_value(this.inputs.mcp_name.clone(), d.name, w, cx);
                    this.set_input_value(this.inputs.mcp_url.clone(), d.url, w, cx);
                    this.set_input_value(this.inputs.mcp_command.clone(), d.command, w, cx);
                    this.set_input_value(this.inputs.mcp_args.clone(), d.args, w, cx);
                    cx.notify();
                });
            }));
        }
        let (v_tr, v_en, v_undo, v_save) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let mut form = Card::new(theme)
            .gap(14.)
            .child(SectionHead::new(theme, "Add / edit server").icon(icon_px(IconName::Plus, 14.)))
            .child(FormField::new(theme, "PRESETS").child(presets))
            .child(Hairline::new(theme))
            .child(FormField::new(theme, "NAME").child(text_input(theme, &self.inputs.mcp_name)))
            .child(
                FormField::new(theme, "TRANSPORT").child(
                    h_stack(10.).flex_wrap()
                        .child(btn(theme, "mcp-transport", format!("Transport: {transport_label}")).secondary().sm().on_click(move |_, _, cx| {
                            v_tr.update(cx, |this, cx| {
                                this.state.mcp_form.transport = match this.state.mcp_form.transport { BotMcpTransport::Stdio => BotMcpTransport::Http, BotMcpTransport::Http => BotMcpTransport::Stdio };
                                cx.notify();
                            });
                        }))
                        .child(toggle_switch(theme, "mcp-enabled", self.state.mcp_form.enabled, if self.state.mcp_form.enabled { "Enabled" } else { "Paused" }).on_click(move |_, _, cx| {
                            v_en.update(cx, |this, cx| { this.state.mcp_form.enabled = !this.state.mcp_form.enabled; cx.notify(); });
                        })),
                ),
            )
            .child(FormField::new(theme, "URL").hint("Used by the HTTP transport.").child(text_input(theme, &self.inputs.mcp_url)))
            .child(FormField::new(theme, "COMMAND").hint("Used by the stdio transport.").child(text_input(theme, &self.inputs.mcp_command)))
            .child(FormField::new(theme, "ARGS").child(text_input(theme, &self.inputs.mcp_args)))
            .child(FormField::new(theme, "HEADER SECRETS (KEY=VALUE)").child(text_area(theme, &self.inputs.mcp_headers)))
            .child(FormField::new(theme, "ENV SECRETS (KEY=VALUE)").child(text_area(theme, &self.inputs.mcp_env)));
        if !self.state.mcp_remove_secret_keys.is_empty() {
            let keys = self.state.mcp_remove_secret_keys.join(", ");
            form = form.child(
                h_stack(8.).justify_between()
                    .child(text_block(format!("Pending secret removals: {keys}"), theme.type_scale.micro, theme.warn.to_hsla()))
                    .child(btn(theme, "mcp-clear-removals", "Undo removals").ghost().sm().on_click(move |_, _, cx| {
                        v_undo.update(cx, |this, cx| { this.state.mcp_remove_secret_keys.clear(); cx.notify(); });
                    })),
            );
        }
        form = form.child(Hairline::new(theme)).child(
            h_stack(6.).justify_end().child(btn(theme, "mcp-save", "Save MCP server").primary().sm().on_click(move |_, w, cx| {
                v_save.update(cx, |this, cx| {
                    let headers = match parse_key_value_lines(&this.inputs.mcp_headers.read(cx).value(), "Header") { Ok(v) => v, Err(e) => return this.fail(e, cx) };
                    let env = match parse_key_value_lines(&this.inputs.mcp_env.read(cx).value(), "Env") { Ok(v) => v, Err(e) => return this.fail(e, cx) };
                    this.state.mcp_form.name = this.inputs.mcp_name.read(cx).value().to_string();
                    this.state.mcp_form.url = this.inputs.mcp_url.read(cx).value().to_string();
                    this.state.mcp_form.command = this.inputs.mcp_command.read(cx).value().to_string();
                    this.state.mcp_form.args = this.inputs.mcp_args.read(cx).value().to_string();
                    this.state.mcp_form.headers = headers;
                    this.state.mcp_form.env = env;
                    let bot_id = match this.state.selected_bot() { Some(b) => b.id.clone(), None => return this.fail("No bot selected.".into(), cx) };
                    match validate_mcp_form(&bot_id, &this.state.mcp_form) {
                        Ok(mut input) => {
                            if !this.state.mcp_remove_secret_keys.is_empty() {
                                input.remove_secret_keys = Some(std::mem::take(&mut this.state.mcp_remove_secret_keys));
                            }
                            this.set_textarea_value(this.inputs.mcp_headers.clone(), String::new(), w, cx);
                            this.set_textarea_value(this.inputs.mcp_env.clone(), String::new(), w, cx);
                            this.dispatch(BotsAction::McpUpsert(input), cx);
                        }
                        Err(e) => this.fail(e, cx),
                    }
                });
            })),
        );
        sections.push(form.into_any_element());

        v_stack(0.).flex_1().min_h_0().min_w_0().child(header).child(PageBody::new("bots-mcp-scroll").children(sections)).into_any_element()
    }

    // ------------------------------------------------------------- Skills

    pub(crate) fn render_skills_tab(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let Some(bot) = self.state.selected_bot().cloned() else {
            return text_block("No bot selected.", theme.type_scale.small, theme.fg_faint.to_hsla());
        };
        let bot_id = bot.id.clone();
        let counts = self.state.skill_counts();
        let skills = self.state.filtered_skills();

        let (v_sync, bid_s) = (cx.entity().clone(), bot_id.clone());
        let header = PageHeader::new(theme, "Skills")
            .count(counts.all)
            .subtitle(format!("{} enabled · bot {} · project {} · global {}", counts.enabled, counts.bot, counts.project, counts.global))
            .action(btn(theme, "skills-sync", "Sync mounted skills").secondary().sm().on_click(move |_, _, cx| {
                let id = bid_s.clone();
                v_sync.update(cx, |this, cx| this.dispatch(BotsAction::SkillSync { bot_id: id }, cx));
            }));

        let v_sc = cx.entity().clone();
        let scope_bar = SegmentedControl::new(
            theme, "skill-scope",
            vec![
                SegmentedOption::new(SkillScopeTab::All, format!("All ({})", counts.all)),
                SegmentedOption::new(SkillScopeTab::Bot, format!("Bot ({})", counts.bot)),
                SegmentedOption::new(SkillScopeTab::Project, format!("Project ({})", counts.project)),
                SegmentedOption::new(SkillScopeTab::Global, format!("Global ({})", counts.global)),
            ],
            SkillScopeTab::from_opt(self.state.skill_scope),
        ).on_select(move |s, _, cx| v_sc.update(cx, |this, cx| { this.state.skill_scope = s.to_opt(); cx.notify(); }));

        let mut sections: Vec<AnyElement> = vec![
            h_stack(8.).flex_wrap().justify_between()
                .child(scope_bar)
                .child(div().w(px(220.)).child(text_input(theme, &self.inputs.skill_search)))
                .into_any_element(),
        ];

        // Skill viewer
        if let Some(viewer) = self.state.skill_viewer.clone() {
            let (v_load, v_close) = (cx.entity().clone(), cx.entity().clone());
            let (slug, name, desc, md) = (viewer.skill.slug.clone(), viewer.skill.name.clone(), viewer.skill.description.clone(), viewer.markdown.clone());
            sections.push(
                Card::new(theme)
                    .gap(10.)
                    .child(SectionHead::new(theme, format!("{} ({})", viewer.skill.name, viewer.skill.slug)).icon(icon_px(IconName::BookOpen, 14.)))
                    .child(render_markdown(&viewer.markdown, &theme, &format!("skill-view-{}", viewer.skill.slug)))
                    .child(Hairline::new(theme))
                    .child(
                        h_stack(6.).justify_end()
                            .child(btn(theme, "skill-viewer-edit", "Load in editor").secondary().sm().on_click(move |_, w, cx| {
                                let (slug, name, desc, md) = (slug.clone(), name.clone(), desc.clone(), md.clone());
                                v_load.update(cx, |this, cx| {
                                    this.state.skill_form = SkillFormDraft { slug: slug.clone(), display_name: name.clone(), description: desc.clone(), markdown: md.clone() };
                                    this.set_input_value(this.inputs.skill_slug.clone(), slug, w, cx);
                                    this.set_input_value(this.inputs.skill_name.clone(), name, w, cx);
                                    this.set_input_value(this.inputs.skill_description.clone(), desc, w, cx);
                                    this.set_textarea_value(this.inputs.skill_markdown.clone(), md, w, cx);
                                    cx.notify();
                                });
                            }))
                            .child(btn(theme, "skill-viewer-close", "Close").ghost().sm().on_click(move |_, _, cx| {
                                v_close.update(cx, |this, cx| { this.state.skill_viewer = None; cx.notify(); });
                            })),
                    )
                    .into_any_element(),
            );
        }

        // Skills list
        let mut list = v_stack(10.).child(SectionHead::new(theme, "Skills").count(skills.len()));
        if skills.is_empty() {
            list = list.child(EmptyState::new(theme, "No skills found", "Change the scope filter, or sync mounted skills to pick them up.").icon(icon_px(IconName::Sparkles, 22.)));
        }
        for skill in skills {
            let scope_str = format!("{:?}", skill.scope).to_lowercase();
            let (s_read, s_copy, key, slug, enabled) = (skill.clone(), skill.clone(), skill.key.clone(), skill.slug.clone(), skill.enabled);
            let v_rd = cx.entity().clone();
            let mut acts = h_stack(5.).flex_none().flex_wrap().child(
                btn(theme, SharedString::from(format!("skill-read-{key}")), "Read").sm().on_click(move |_, _, cx| {
                    let s = s_read.clone();
                    v_rd.update(cx, |this, cx| match this.state.skill_reader_action(&s) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) });
                }),
            );
            if s_copy.scope != BotSkillScope::Bot {
                let (v_cp, bid) = (cx.entity().clone(), bot_id.clone());
                acts = acts.child(btn(theme, SharedString::from(format!("skill-copy-{key}")), "Copy to bot").ghost().sm().on_click(move |_, _, cx| {
                    let (s, bid) = (s_copy.clone(), bid.clone());
                    v_cp.update(cx, |this, cx| {
                        this.state.skill_copy_target_bot = bid;
                        this.state.skill_copy_target_slug = this.inputs.skill_copy_slug.read(cx).value().to_string();
                        match this.state.skill_copy_action(&s) { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) }
                    });
                }));
            }
            if skill.toggleable {
                let (v_tg, bid, k) = (cx.entity().clone(), bot_id.clone(), key.clone());
                acts = acts.child(btn(theme, SharedString::from(format!("skill-toggle-{key}")), if enabled { "Pause" } else { "Enable" }).ghost().sm().on_click(move |_, _, cx| {
                    let (bid, k) = (bid.clone(), k.clone());
                    v_tg.update(cx, |this, cx| this.dispatch(BotsAction::SkillToggle { bot_id: bid, skill_key: k, enabled: !enabled }, cx));
                }));
            }
            if skill.editable {
                let (v_dl, bid, sl) = (cx.entity().clone(), bot_id.clone(), slug.clone());
                acts = acts.child(btn(theme, SharedString::from(format!("skill-del-{key}")), "Delete").danger().sm().on_click(move |_, _, cx| {
                    let (bid, sl) = (bid.clone(), sl.clone());
                    v_dl.update(cx, |this, cx| this.dispatch(BotsAction::SkillDelete { bot_id: bid, slug: sl }, cx));
                }));
            }
            let mut card = Card::new(theme)
                .child(
                    h_stack(10.).justify_between()
                        .child(
                            h_stack(7.).flex_1().min_w_0()
                                .child(StatusDot::new(if enabled { theme.ok } else { theme.fg_faint }.to_hsla()))
                                .child(div().flex_1().min_w_0().child(EllipsisLine::new(skill.name.clone(), theme.type_scale.base_md, theme.fg.to_hsla()).semibold()))
                                .child(PillBadge::new(theme, scope_str, Tone::Neutral))
                                .child(PillBadge::new(theme, if enabled { "Enabled" } else { "Paused" }, if enabled { Tone::Ok } else { Tone::Neutral })),
                        )
                        .child(acts),
                )
                .child(icon_line_tip(theme, SharedString::from(format!("skill-slug-{key}")), IconName::FileText, format!("{slug}{}", if skill.mounted { " · mounted" } else { " · not mounted" })));
            if !skill.description.trim().is_empty() {
                card = card.child(clamp_text(skill.description.clone(), theme.type_scale.small, theme.fg_dim.to_hsla(), 2));
            }
            if let Some(src) = skill.project_name.as_ref().or(skill.source_label.as_ref()) {
                card = card.child(icon_line(theme, IconName::Folder, src.clone()));
            }
            list = list.child(card);
        }
        sections.push(list.into_any_element());

        // Skill editor card
        let (v_gen, v_tpl, v_save) = (cx.entity().clone(), cx.entity().clone(), cx.entity().clone());
        let editor = Card::new(theme)
            .gap(14.)
            .child(SectionHead::new(theme, "Skill editor").icon(icon_px(IconName::Wrench, 14.)))
            .child(
                FormField::new(theme, "NAME").child(
                    h_stack(6.)
                        .child(div().flex_1().min_w_0().child(text_input(theme, &self.inputs.skill_name)))
                        .child(btn(theme, "skill-gen-slug", "Slug from name").ghost().sm().on_click(move |_, w, cx| {
                            v_gen.update(cx, |this, cx| {
                                let slug = slugify_skill_name(&this.inputs.skill_name.read(cx).value());
                                this.set_input_value(this.inputs.skill_slug.clone(), slug, w, cx);
                            });
                        })),
                ),
            )
            .child(FormField::new(theme, "SLUG").child(text_input(theme, &self.inputs.skill_slug)))
            .child(FormField::new(theme, "DESCRIPTION").child(text_input(theme, &self.inputs.skill_description)))
            .child(FormField::new(theme, "SKILL.md").child(text_area(theme, &self.inputs.skill_markdown)))
            .child(Hairline::new(theme))
            .child(
                h_stack(6.).flex_wrap().justify_end()
                    .child(btn(theme, "skill-default-template", "Insert template").ghost().sm().on_click(move |_, w, cx| {
                        v_tpl.update(cx, |this, cx| {
                            let slug = this.inputs.skill_slug.read(cx).value().to_string();
                            let name = this.inputs.skill_name.read(cx).value().to_string();
                            let desc = this.inputs.skill_description.read(cx).value().to_string();
                            let md = build_default_skill_markdown(&slug, Some(&name), Some(&desc));
                            this.set_textarea_value(this.inputs.skill_markdown.clone(), md, w, cx);
                        });
                    }))
                    .child(btn(theme, "skill-save", "Save skill").primary().sm().on_click(move |_, _, cx| {
                        v_save.update(cx, |this, cx| {
                            this.state.skill_form = SkillFormDraft {
                                slug: this.inputs.skill_slug.read(cx).value().to_string(),
                                display_name: this.inputs.skill_name.read(cx).value().to_string(),
                                description: this.inputs.skill_description.read(cx).value().to_string(),
                                markdown: this.inputs.skill_markdown.read(cx).value().to_string(),
                            };
                            match this.state.skill_editor_action() { Ok(a) => this.dispatch(a, cx), Err(e) => this.fail(e, cx) }
                        });
                    })),
            );
        sections.push(editor.into_any_element());

        v_stack(0.).flex_1().min_h_0().min_w_0().child(header).child(PageBody::new("bots-skills-scroll").children(sections)).into_any_element()
    }
}
