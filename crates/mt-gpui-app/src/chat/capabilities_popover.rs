//! Merged "MCP servers & Skills" popover projection onto GPUI elements.

use gpui::Focusable as _;
use mt_gpui_chat::model::capabilities_panel::{
    filter_panel_servers, mcp_empty_state, mcp_row, mcp_section_badge, note_is_live_caption,
    skill_row, skills_empty_text, skills_section_badge, StatusTone,
};
use mt_gpui_chat::model::mcp_panel::{McpPanelServer, McpPanelState};
use mt_gpui_theme::MONO_FONT_FAMILY;
use mt_gpui_ui::{h_stack, v_stack};

use super::workspace_render::{muted_line, pill_chip, popup_search_bar, status_dot_el};
use super::*;

const PANEL_WIDTH: f32 = 360.0;
const PANEL_MAX_HEIGHT: f32 = 460.0;
const ROW_PAD_X: f32 = 8.0;
const ROW_INDENT: f32 = 12.0;

fn tone_color(theme: &GraphiteTheme, tone: StatusTone) -> Hsla {
    match tone {
        StatusTone::Ok => theme.ok.to_hsla(),
        StatusTone::Warn => theme.warn.to_hsla(),
        StatusTone::Danger => theme.danger.to_hsla(),
        StatusTone::Muted => theme.fg_faint.to_hsla(),
    }
}

fn tone_wash(theme: &GraphiteTheme, tone: StatusTone) -> Hsla {
    Hsla { a: 0.14, ..tone_color(theme, tone) }
}

fn section_title(text: &'static str, theme: &GraphiteTheme) -> gpui::Div {
    div().flex_none().text_size(px(theme.type_scale.micro)).font_weight(FontWeight::SEMIBOLD).text_color(theme.fg_faint.to_hsla()).child(text)
}

fn notice_strip(text: String, color: Hsla, wash: Hsla, theme: &GraphiteTheme) -> gpui::Div {
    div().min_w_0().overflow_hidden().px(px(6.)).py(px(3.)).rounded(px(4.)).bg(wash).text_size(px(theme.type_scale.micro)).text_color(color).child(text)
}

fn compact_button(
    id: SharedString, label: &'static str, icon: Option<IconName>, emphasized: bool,
    theme: &GraphiteTheme, cx: &mut Context<ChatWorkspace>,
    handler: impl Fn(&mut ChatWorkspace, &ClickEvent, &mut Window, &mut Context<ChatWorkspace>) + 'static,
) -> AnyElement {
    let fg = if emphasized { theme.accent } else { theme.fg_dim }.to_hsla();
    let border = if emphasized { theme.accent_ring } else { theme.rule }.to_hsla();
    let hover_bg = theme.row_hover.to_hsla();
    let mut chip = h_stack(4.0)
        .id(id).flex_none().h(px(20.)).px(px(6.)).rounded(px(4.)).border_1().border_color(border)
        .text_size(px(theme.type_scale.micro)).text_color(fg).cursor_pointer().hover(move |s| s.bg(hover_bg));
    if let Some(icon) = icon { chip = chip.child(Icon::new(icon).with_size(px(11.)).text_color(fg)); }
    chip.child(label).on_click(cx.listener(handler)).into_any_element()
}

fn server_actions(index: usize, server: &McpPanelServer, panel: &McpPanelState, theme: &GraphiteTheme, cx: &mut Context<ChatWorkspace>) -> gpui::Div {
    let mut controls = h_stack(4.0).flex_none();
    for action in panel.row_actions(server) {
        let name = server.name.clone();
        let label = match action {
            RowAction::SignIn => "Sign in", RowAction::Reconnect => "Reconnect",
            RowAction::Done => "Done", RowAction::OpenAgain => "Open again", RowAction::CancelSignIn => "Cancel",
        };
        let id = SharedString::from(format!("chat-mcp-action-{index}-{label}"));
        controls = controls.child(match action {
            RowAction::OpenAgain => {
                let url = panel.sign_in.as_ref().filter(|s| s.server == server.name).map(|s| s.url.clone()).unwrap_or_default();
                compact_button(id, label, Some(IconName::ExternalLink), true, theme, cx, move |_, _, _, cx| cx.emit(ChatWorkspaceEvent::OpenLink(url.clone())))
            }
            RowAction::CancelSignIn => compact_button(id, label, Some(IconName::Close), false, theme, cx, |this, _, _, cx| {
                if let Some(slot) = this.sessions.get_mut(this.active) { slot.state.mcp_panel.sign_in = None; }
                cx.notify();
            }),
            other => {
                let (mcp_act, icon) = match other {
                    RowAction::Reconnect | RowAction::Done => (McpAction::Reconnect { server: name }, IconName::RefreshCw),
                    _ => (McpAction::SignIn { server: name }, IconName::User),
                };
                compact_button(id, label, Some(icon), true, theme, cx, move |this, _, _, cx| this.mcp_do_action(mcp_act.clone(), cx))
            }
        });
    }
    if panel.can_toggle() && server.can_toggle {
        let (enabled, name) = (server.enabled, server.name.clone());
        controls = controls.child(compact_button(
            SharedString::from(format!("chat-mcp-toggle-{index}")),
            if enabled { "Disable" } else { "Enable" }, None, false, theme, cx,
            move |this, _, _, cx| this.mcp_do_action(McpAction::Toggle { server: name.clone(), enabled: !enabled }, cx),
        ));
    }
    controls
}

fn server_row(
    index: usize, server: &McpPanelServer,
    reported: Option<&mt_gpui_chat::model::capabilities::ChatMcpServerInfo>,
    panel: &McpPanelState, theme: &GraphiteTheme, cx: &mut Context<ChatWorkspace>,
) -> AnyElement {
    let row = mcp_row(server, reported);
    let (color, wash, hover_bg) = (tone_color(theme, row.tone), tone_wash(theme, row.tone), theme.row_hover.to_hsla());
    let mut head = h_stack(6.0).min_w_0().child(status_dot_el(color)).child(
        div().flex_1().min_w_0().overflow_hidden().text_ellipsis().font_weight(FontWeight::SEMIBOLD).text_size(px(theme.type_scale.base_sm)).child(row.name),
    );
    if let Some(pill) = row.pill { head = head.child(pill_chip(pill, color, wash, theme)); }
    head = head.child(server_actions(index, server, panel, theme, cx));

    let mut el = v_stack(2.0)
        .id(("chat-mcp-row", index)).px(px(ROW_PAD_X)).py(px(5.)).rounded(px(5.)).hover(move |s| s.bg(hover_bg))
        .child(head)
        .child(div().pl(px(ROW_INDENT)).min_w_0().overflow_hidden().text_ellipsis().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(row.meta));
    if let Some(notice) = row.notice {
        el = el.child(div().ml(px(ROW_INDENT)).mt(px(2.)).child(notice_strip(notice, color, wash, theme)));
    }
    el.into_any_element()
}

fn skill_row_element(skill: &mt_gpui_chat::model::capabilities::ChatSkillInfo, agent: &str, theme: &GraphiteTheme, cx: &mut Context<ChatWorkspace>) -> AnyElement {
    let row = skill_row(agent, skill);
    let (hover_bg, command) = (theme.row_hover.to_hsla(), row.command);
    let mut el = h_stack(8.0)
        .id(SharedString::from(row.id)).min_w_0().px(px(ROW_PAD_X)).py(px(4.)).rounded(px(5.)).cursor_pointer().hover(move |s| s.bg(hover_bg))
        .child(div().flex_none().max_w(px(190.)).min_w_0().overflow_hidden().text_ellipsis().font_family(MONO_FONT_FAMILY).text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla()).child(row.label));
    if let Some(detail) = row.detail {
        el = el.child(div().flex_1().min_w_0().overflow_hidden().text_ellipsis().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(detail));
    }
    el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.insert_skill_command(&command, window, cx))).into_any_element()
}

pub(super) fn render_capabilities_popover(workspace: &ChatWorkspace, theme: GraphiteTheme, window: &Window, cx: &mut Context<ChatWorkspace>) -> AnyElement {
    if !workspace.cap_open { return div().into_any_element(); }
    let Some((x, y)) = workspace.cap_anchor else { return div().into_any_element(); };
    let (cap, panel, agent) = workspace.active_slot()
        .map(|s| (s.state.capabilities.clone(), s.state.mcp_panel.clone(), s.state.agent.command()))
        .unwrap_or_else(|| (Default::default(), Default::default(), "pi"));
    let (_, skills) = mt_gpui_chat::model::capabilities::filter_capabilities(&workspace.cap_query, &cap.mcp_servers, &cap.skills);
    let visible = filter_panel_servers(&workspace.cap_query, &panel.servers);

    let badge = if panel.loading && visible.is_empty() { "Loading…".into() } else { mcp_section_badge(visible.iter().copied()) };
    let mut mcp_section = v_stack(2.0).child(
        h_stack(6.0).px(px(ROW_PAD_X)).pt(px(4.)).pb(px(2.))
            .child(section_title("MCP SERVERS", &theme))
            .child(pill_chip(badge, theme.fg_faint.to_hsla(), theme.row_solid.to_hsla(), &theme))
            .child(div().flex_1())
            .child(compact_button("chat-mcp-refresh".into(), if panel.open { "Refresh" } else { "Open" }, Some(IconName::RefreshCw), false, &theme, cx, |this, _, _, cx| this.refresh_mcp(cx))),
    );
    if !panel.note.is_empty() && !note_is_live_caption(&panel.note) { mcp_section = mcp_section.child(muted_line(panel.note.clone(), &theme)); }
    if !panel.fallback_reason.is_empty() {
        mcp_section = mcp_section.child(div().px(px(ROW_PAD_X)).py(px(2.)).child(notice_strip(format!("The live status request failed: {}", panel.fallback_reason), theme.warn.to_hsla(), tone_wash(&theme, StatusTone::Warn), &theme)));
    }
    if !panel.error.is_empty() {
        mcp_section = mcp_section.child(div().px(px(ROW_PAD_X)).py(px(2.)).child(notice_strip(panel.error.clone(), theme.danger.to_hsla(), tone_wash(&theme, StatusTone::Danger), &theme)));
    }
    if let Some(empty) = mcp_empty_state(&workspace.cap_query, panel.open, panel.loading, visible.len(), skills.len()) {
        mcp_section = mcp_section.child(muted_line(empty.text(), &theme));
    }
    for (index, server) in visible.iter().enumerate() {
        let reported = cap.mcp_servers.iter().find(|e| e.name == server.name);
        mcp_section = mcp_section.child(server_row(index, server, reported, &panel, &theme, cx));
    }

    let mut skills_section = v_stack(1.0).child(
        h_stack(6.0).px(px(ROW_PAD_X)).pt(px(4.)).pb(px(2.))
            .child(section_title("Skills", &theme))
            .child(pill_chip(skills_section_badge(skills.len()), theme.fg_faint.to_hsla(), theme.row_solid.to_hsla(), &theme)),
    );
    if skills.is_empty() { skills_section = skills_section.child(muted_line(skills_empty_text(&workspace.cap_query), &theme)); }
    for skill in &skills { skills_section = skills_section.child(skill_row_element(skill, agent, &theme, cx)); }

    let focused = workspace.cap_filter.read(cx).focus_handle(cx).is_focused(window);
    let popover = v_stack(0.0)
        .id("chat-capabilities-popup").w(px(PANEL_WIDTH)).max_h(px(PANEL_MAX_HEIGHT)).overflow_hidden()
        .rounded(px(8.)).bg(theme.surface.to_hsla()).border_1().border_color(theme.rule_strong.to_hsla())
        .shadow(theme.shadow.to_box_shadows()).occlude().text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla())
        .on_mouse_down_out(cx.listener(|this, event: &gpui::MouseDownEvent, _w, cx| {
            if event.button == gpui::MouseButton::Left {
                this.dismissed_cap = this.cap_tab_id.clone().or_else(|| this.active_slot().map(|s| s.state.tab_id.clone()));
            }
            this.cap_open = false; this.cap_anchor = None; this.cap_tab_id = None;
            cx.notify();
        }))
        .child(div().flex_none().p(px(8.)).border_b_1().border_color(theme.rule.to_hsla()).child(
            popup_search_bar("chat-cap-filter", &workspace.cap_filter, focused, &theme, cx, |this, _, window, cx| {
                this.cap_filter.update(cx, |s, cx| s.focus(window, cx));
            }),
        ))
        .child(
            v_stack(2.0).id("chat-capabilities-body").flex_1().min_h_0().overflow_y_scroll().p(px(6.))
                .child(mcp_section)
                .child(div().h(px(1.)).mx(px(ROW_PAD_X)).my(px(4.)).bg(theme.rule.to_hsla()))
                .child(skills_section),
        );

    deferred(anchored().anchor(Anchor::TopRight).position(point(px(x as f32 + 4.0), px(y as f32 + 6.0))).snap_to_window_with_margin(px(8.)).child(popover))
        .with_priority(2).into_any_element()
}
