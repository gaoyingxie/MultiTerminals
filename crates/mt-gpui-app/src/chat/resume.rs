//! `/resume`: switch a chat tab to another past conversation, plus the compact session picker card.

use gpui::Focusable as _;
use mt_core::chat::ChatSessionSummary;
use mt_gpui_chat::model::protocol::{codex_request_line, codex_thread_resume_params, pi_switch_session_line};
use mt_gpui_ui::{h_stack, v_stack};

use super::engine::Effect;
use super::workspace_render::{muted_line, pill_chip, popup_search_bar};
use super::*;

const RESUME_KEY_CONTEXT: &str = "ChatResumePicker";
const LIST_MAX_HEIGHT: f32 = 280.0;
const ROW_PAD_X: f32 = 8.0;
const ROW_INDENT: f32 = 12.0;
const RESUME_TITLE_MAX_CHARS: usize = 120;
const RESUME_TITLE_FALLBACK: &str = "Chat";

fn normalize_resume_title(title: &str) -> String {
    let flat = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.is_empty() {
        return RESUME_TITLE_FALLBACK.to_string();
    }
    if flat.chars().count() <= RESUME_TITLE_MAX_CHARS {
        return flat;
    }
    let mut clipped: String = flat.chars().take(RESUME_TITLE_MAX_CHARS - 1).collect();
    clipped.push('…');
    clipped
}

impl ChatSessionState {
    pub fn apply_resume_target(&mut self, conversation_id: &str, session_path: Option<&str>) {
        self.conversation_id = Some(conversation_id.into());
        self.session_file = session_path.map(str::to_string);
        self.messages.clear();
        self.task_dock = Default::default();
        self.usage = None; self.pending_tps = None;
        self.approval = None;
        self.pending_history_replay = true;
    }

    /// True when this state is the locked Bot Main coordinator thread.
    pub fn is_fixed_main(&self) -> bool {
        self.bot_id.is_some()
            && self.title.trim().eq_ignore_ascii_case("main")
            && self.title_auto != Some(true)
    }

    /// Adopt the title of the history session picked by `/resume`.
    ///
    /// An explicit switch replaces the old auto or hand-edited title, while
    /// the fixed Bot Main thread stays `"Main"`. `title_auto` is reset so a
    /// later agent-reported name (Pi `session_info_changed`, Claude
    /// `session_title_changed`, Codex `thread/name/updated`) can refine it.
    /// Returns true when the title or its auto flag changed.
    pub fn apply_resume_title(&mut self, title: Option<&str>) -> bool {
        if self.is_fixed_main() {
            return false;
        }
        let next = title.map(normalize_resume_title).unwrap_or_else(|| self.header_title());
        let next_auto = Some(true);
        if self.title == next && self.title_auto == next_auto {
            return false;
        }
        self.title = next;
        self.title_auto = next_auto;
        true
    }

    pub fn resume_pi_session(&mut self, session_id: &str, session_path: &str) -> Vec<Effect> {
        if self.busy {
            self.add_system("Wait for this turn to finish, or press Stop, before resuming another session.");
            return Vec::new();
        }
        let req_id = self.next_pi_id();
        self.pending_pi_resume = Some((session_id.into(), session_path.into()));
        vec![Effect::SendLine(pi_switch_session_line(&req_id, session_path))]
    }

    pub fn resume_codex_thread(&mut self, thread_id: &str) -> Vec<Effect> {
        if self.busy {
            self.add_system("Wait for this turn to finish, or press Stop, before resuming another session.");
            return Vec::new();
        }
        self.messages.clear();
        self.task_dock = Default::default();
        self.usage = None; self.pending_tps = None;
        self.approval = None;
        self.codex_turns.clear();
        let id = self.next_codex_request("thread/resume");
        let params = codex_thread_resume_params(thread_id, &self.cwd, self.model.as_deref(), self.permission, self.codex_developer_instructions.as_deref());
        vec![Effect::SendLine(codex_request_line(id, "thread/resume", params))]
    }
}

pub(super) fn filter_resume_sessions<'a>(query: &str, sessions: &'a [ChatSessionSummary]) -> Vec<&'a ChatSessionSummary> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() { return sessions.iter().collect(); }
    sessions.iter().filter(|s| {
        let hay = format!("{} {} {}", s.title, s.id, s.path).to_lowercase();
        words.iter().all(|w| hay.contains(w.as_str()))
    }).collect()
}

pub(super) fn resume_count_badge(query: &str, total: usize, visible: usize) -> String {
    if query.trim().is_empty() { total.to_string() } else { format!("{visible} / {total}") }
}

pub(super) fn resume_empty_state(query: &str, total: usize, agent: AgentKind) -> Option<String> {
    if total == 0 { return Some(format!("No {} session to resume in this directory yet.", agent.label())); }
    (!query.trim().is_empty()).then(|| format!("No session matches “{}”.", query.trim()))
}

pub(super) fn clamp_selection(selected: usize, len: usize) -> usize {
    if len == 0 { 0 } else { selected.min(len - 1) }
}

pub(super) fn relative_time_label(updated_at_ms: u64, now_ms: u64) -> String {
    if updated_at_ms == 0 { return "—".into(); }
    let elapsed = now_ms.saturating_sub(updated_at_ms);
    const MIN: u64 = 60_000;
    const HR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HR;
    if elapsed < MIN { "just now".into() }
    else if elapsed < HR { format!("{}m ago", elapsed / MIN) }
    else if elapsed < DAY { format!("{}h ago", elapsed / HR) }
    else if elapsed < 7 * DAY { format!("{}d ago", elapsed / DAY) }
    else if elapsed < 30 * DAY { format!("{}w ago", elapsed / (7 * DAY)) }
    else { format!("{}mo ago", elapsed / (30 * DAY)) }
}

pub(super) fn resume_row_meta(session: &ChatSessionSummary) -> String {
    let short_id: String = session.id.chars().take(8).collect();
    let file = std::path::Path::new(&session.path).file_name().and_then(|n| n.to_str()).unwrap_or(&session.path);
    format!("{short_id} · {file}")
}

pub(super) fn sync_resume_ui(workspace: &mut ChatWorkspace, window: &mut Window, cx: &mut Context<ChatWorkspace>) {
    let Some(tab_id) = workspace.resume_picker.as_ref().map(|p| p.tab_id.clone()) else {
        if workspace.resume_ui_tab.take().is_some() {
            workspace.resume_query.clear();
            workspace.resume_selected = 0;
            workspace.resume_filter.update(cx, |s, cx| s.set_value("", window, cx));
        }
        return;
    };
    if workspace.resume_ui_tab.as_deref() == Some(tab_id.as_str()) { return; }
    workspace.resume_ui_tab = Some(tab_id);
    workspace.resume_query.clear();
    workspace.resume_selected = 0;
    workspace.resume_filter.update(cx, |s, cx| { s.set_value("", window, cx); s.focus(window, cx); });
}

impl ChatWorkspace {
    pub(super) fn resume_picker_keystroke(&mut self, event: &gpui::KeystrokeEvent, cx: &mut Context<Self>) {
        if self.resume_picker.is_none() || event.keystroke.modifiers.modified() { return; }
        let inside = event.context_stack.iter().any(|c| c.primary().is_some_and(|e| e.key.as_ref() == RESUME_KEY_CONTEXT));
        if !inside { return; }
        let visible_len = self.resume_picker.as_ref().map_or(0, |p| filter_resume_sessions(&self.resume_query, &p.sessions).len());
        let selected = clamp_selection(self.resume_selected, visible_len);
        match event.keystroke.key.as_str() {
            "up" => { self.resume_selected = selected.saturating_sub(1); cx.notify(); }
            "down" => { self.resume_selected = clamp_selection(selected + 1, visible_len); cx.notify(); }
            "enter" => {
                let target = self.resume_picker.as_ref().and_then(|p| {
                    filter_resume_sessions(&self.resume_query, &p.sessions).get(selected).map(|s| (p.tab_id.clone(), s.id.clone(), s.path.clone()))
                });
                if let Some((tab_id, id, path)) = target { self.activate_resume_picker_item(&tab_id, &id, &path, cx); }
            }
            "escape" => self.close_resume_picker(cx),
            _ => {}
        }
    }
}


#[allow(clippy::too_many_arguments)]
fn session_row(
    index: usize, session: &ChatSessionSummary, current: bool, selected: bool,
    agent: AgentKind, theme: &GraphiteTheme, now_ms: u64, tab_id: &str, cx: &mut Context<ChatWorkspace>,
) -> AnyElement {
    let (hover_bg, selected_bg, selected_ring) = (theme.row_hover.to_hsla(), theme.accent_wash_weak.to_hsla(), theme.accent_ring.to_hsla());
    let mut head = h_stack(6.0).min_w_0().child(Icon::default().path(agent.icon()).with_size(px(12.)).text_color(agent.icon_color(theme).to_hsla())).child(
        div().flex_1().min_w_0().overflow_hidden().text_ellipsis().font_weight(FontWeight::SEMIBOLD)
            .text_size(px(theme.type_scale.base_sm)).text_color(theme.fg.to_hsla()).child(session.title.clone()),
    );
    if current { head = head.child(pill_chip("Current", theme.fg_dim.to_hsla(), theme.row_solid.to_hsla(), theme)); }
    head = head.child(div().flex_none().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(relative_time_label(session.updated_at, now_ms)));

    let (tab_for_click, id, path) = (tab_id.to_string(), session.id.clone(), session.path.clone());
    v_stack(2.0)
        .id(SharedString::from(format!("chat-resume-item-{index}"))).px(px(ROW_PAD_X)).py(px(5.)).rounded(px(5.))
        .border_1().border_color(if selected { selected_ring } else { gpui::transparent_black() })
        .when(selected, |r| r.bg(selected_bg)).cursor_pointer()
        .hover(move |s| s.bg(if selected { selected_bg } else { hover_bg }))
        .child(head)
        .child(div().pl(px(ROW_INDENT)).min_w_0().overflow_hidden().text_ellipsis().text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child(resume_row_meta(session)))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.activate_resume_picker_item(&tab_for_click, &id, &path, cx)))
        .into_any_element()
}

pub(super) fn render_resume_picker(workspace: &ChatWorkspace, theme: GraphiteTheme, window: &Window, cx: &mut Context<ChatWorkspace>) -> AnyElement {
    let Some(picker) = workspace.resume_picker.as_ref() else { return div().into_any_element(); };
    let (tab_id, agent, total) = (picker.tab_id.clone(), picker.agent, picker.sessions.len());
    let visible = filter_resume_sessions(&workspace.resume_query, &picker.sessions);
    let selected = clamp_selection(workspace.resume_selected, visible.len());
    let now_ms = ChatSessionState::now_ms_u64();

    let header = h_stack(6.0).px(px(ROW_PAD_X)).pt(px(6.)).pb(px(4.))
        .child(Icon::new(IconName::Clock).with_size(px(13.)).text_color(theme.fg_dim.to_hsla()))
        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme.fg.to_hsla()).child(if picker.bot_id.is_some() { "Bot history" } else { "Resume session" }))
        .child(pill_chip(agent.label(), theme.fg_dim.to_hsla(), theme.row_solid.to_hsla(), &theme))
        .child(div().flex_1())
        .child(pill_chip(resume_count_badge(&workspace.resume_query, total, visible.len()), theme.fg_faint.to_hsla(), theme.row_solid.to_hsla(), &theme))
        .child(
            div().id("chat-resume-close").flex_none().flex().items_center().justify_center().size(px(20.)).rounded(px(4.))
                .cursor_pointer().text_color(theme.fg_dim.to_hsla()).hover(move |s| s.bg(theme.row_hover.to_hsla()))
                .child(Icon::new(IconName::Close).with_size(px(12.)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_resume_picker(cx))),
        );

    let focused = workspace.resume_filter.read(cx).focus_handle(cx).is_focused(window);
    let filter_row = div().flex_none().px(px(ROW_PAD_X)).pb(px(6.)).border_b_1().border_color(theme.rule.to_hsla()).child(
        popup_search_bar("chat-resume-filter", &workspace.resume_filter, focused, &theme, cx, |this, _, window, cx| {
            this.resume_filter.update(cx, |s, cx| s.focus(window, cx));
        }),
    );

    let empty = if picker.bot_id.is_some() {
        if total == 0 { Some("No bot history yet.".to_string()) }
        else { (!workspace.resume_query.trim().is_empty()).then(|| format!("No session matches “{}”.", workspace.resume_query.trim())) }
    } else {
        resume_empty_state(&workspace.resume_query, total, agent)
    };
    let body = if let Some(empty) = empty {
        div().flex_none().child(muted_line(empty, &theme)).into_any_element()
    } else {
        let mut list = v_stack(2.0).id("chat-resume-list").max_h(px(LIST_MAX_HEIGHT)).overflow_y_scroll().p(px(6.));
        for (index, session) in visible.iter().enumerate() {
            list = list.child(session_row(index, session, picker.current_id.as_deref() == Some(session.id.as_str()), index == selected, agent, &theme, now_ms, &tab_id, cx));
        }
        list.into_any_element()
    };

    let hint = div().flex_none().px(px(ROW_PAD_X)).py(px(4.)).border_t_1().border_color(theme.rule.to_hsla())
        .text_size(px(theme.type_scale.micro)).text_color(theme.fg_faint.to_hsla()).child("↑ ↓ select · Enter resume · Esc close");

    v_stack(0.0).id("chat-resume-picker").key_context(RESUME_KEY_CONTEXT).flex_none()
        .bg(theme.surface.to_hsla()).border_b_1().border_color(theme.accent.to_hsla())
        .text_size(px(theme.type_scale.small)).text_color(theme.fg.to_hsla())
        .child(header).child(filter_row).child(body).child(hint).into_any_element()
}
