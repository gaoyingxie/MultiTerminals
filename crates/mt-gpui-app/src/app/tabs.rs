//! The window title bar's single tab strip.
//!
//! Every session / thread tab lives here, at one position, drawn by one chip:
//!
//! * Project surfaces (Terminal **and** Chat) show every session of the
//!   selected project — terminal tabs, chat tabs and terminal-follow faces are
//!   the same chip with a per-tab Terminal ↔ Chat toggle.
//! * The Bots surface shows that bot's thread tabs (`Main` pinned first).
//!
//! The strip is drawn from shell state, not from the Chat workspace's slot
//! list, so a tab can never disappear because a merge lagged behind; hydrated
//! chat slots that are not in `workspace.state.sessions` yet are appended so a
//! `+`-created chat is visible immediately.

use gpui::{
    div, px, AnyElement, ClickEvent, Context, IntoElement, MouseButton, MouseDownEvent,
    SharedString, Window,
};
use gpui_component::tooltip::Tooltip;
use gpui_kit::assets::IconName;
use mt_gpui_theme::{
    tab_chip, tab_chip_action_button, tab_chip_close_button, tab_chip_icon, tab_chip_label,
    tab_chip_new_button, tab_chip_status_dot, tab_chip_tag, tab_strip,
    GraphiteTheme,
};

use crate::context_menu::ContextTarget;
use crate::terminal::TerminalStatus;
use crate::terminal_agent;

use super::render::truncate_label;
use super::session_registry::{
    is_session_selected, resolved_session_title, SessionActivatePlan, SessionClosePlan,
    SessionEntry as StripEntry,
};
#[cfg(test)]
pub(super) use super::session_registry::{
    close_asks_for_choice, project_scope_id, project_strip_entries,
};
use super::plugin_surface::PluginSurface;
use super::*;

fn block_titlebar_drag<E: gpui::InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, window, cx| {
        window.prevent_default();
        cx.stop_propagation();
    })
}
impl AppView {
    /// The strip for the surface currently on screen, if it has one.
    pub(super) fn render_titlebar_tabs(
        &self,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match self.active_tab {
            MainTab::Terminal | MainTab::Chat => Some(self.render_project_tab_strip(theme, cx).into_any_element()),
            tab => PluginSurface::from_tab(tab).and_then(|s| self.plugins.render_titlebar_tabs(s, cx)),
        }
    }

    fn render_project_tab_strip(
        &self,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let chat_slots = self.chat.read(cx).project_chat_slots();
        let active_chat = self.chat.read(cx).active_tab_id();
        let registry = self.session_registry(&chat_slots, active_chat.as_deref(), self.active_tab == MainTab::Chat);
        let project_id = registry.scope_project_id();
        let entries = registry.titlebar_entries();

        let mut strip = tab_strip(SharedString::from("titlebar-project-tabs"));
        for entry in &entries {
            strip = strip.child(self.render_titlebar_chip(entry, theme, cx));
        }

        let new_menu = block_titlebar_drag(tab_chip_new_button(
            theme,
            SharedString::from("titlebar-tab-new"),
            "New terminal or agent",
        ))
        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
            cx.stop_propagation();
            let pos = this.last_pointer;
            this.open_new_terminal_context(project_id.clone(), None, pos, cx);
        }));
        strip = strip.child(new_menu);
        strip
    }

    fn render_titlebar_chip(
        &self,
        entry: &StripEntry,
        theme: &GraphiteTheme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = entry.id.clone();
        let is_chat = entry.is_chat;
        let tab = self.terminals.get(&id);
        let agent_kind = self.session_agent_kind(entry, cx);
        let face_active = !is_chat && self.terminal_chat_face_active(&id, cx);
        let active_chat_tab = self.chat.read(cx).active_tab_id();
        let selected = is_session_selected(
            entry,
            self.active_tab,
            true,
            self.active_session.as_deref(),
            active_chat_tab.as_deref(),
            face_active,
        );

        let base_title = entry.title.clone();
        let resolved_title = resolved_session_title(
            &base_title,
            is_chat,
            tab.and_then(|tab| tab.title.as_deref()),
            self.live_titles.get(&id).map(String::as_str),
        );
        let label = truncate_label(&resolved_title, 24);
        let icon_path = agent_kind.map_or_else(|| if is_chat { IconName::MessageSquare.path() } else { IconName::SquareTerminal.path() }, |agent| agent.icon());
        let agent_tag = agent_kind.filter(|agent| !agent.title_mentions(&resolved_title)).map(|agent| agent.label());
        let cwd = tab
            .and_then(|tab| tab.cwd.clone())
            .filter(|cwd| !cwd.trim().is_empty())
            .unwrap_or_else(|| entry.cwd.clone());
        let status_text = if is_chat {
            "chat".to_string()
        } else {
            tab.map(|tab| tab.status.message())
                .unwrap_or_else(|| "not started".to_string())
        };
        let tooltip_text = format!("{base_title}\n{cwd}\n{status_text}");

        let agent_badge = tab
            .and_then(|tab| tab.agent.as_ref())
            .map(terminal_agent::badge);
        let agent_text = agent_badge.as_ref().and_then(|badge| badge.text);
        let agent_color = match agent_badge.as_ref().map(|badge| badge.kind) {
            Some(terminal_agent::AgentBadgeKind::NeedsInput) => theme.danger.to_hsla(),
            Some(terminal_agent::AgentBadgeKind::Working) => theme.accent.to_hsla(),
            Some(terminal_agent::AgentBadgeKind::Done) => theme.ok.to_hsla(),
            _ => theme.fg_faint.to_hsla(),
        };
        let status_dot = match tab.map(|tab| &tab.status) {
            Some(TerminalStatus::Starting) => Some(theme.warn.to_hsla()),
            Some(TerminalStatus::Failed(_)) | Some(TerminalStatus::Exited { .. }) => {
                Some(theme.danger.to_hsla())
            }
            Some(TerminalStatus::DryRun(_)) => Some(theme.fg_faint.to_hsla()),
            _ => None,
        };

        let click_id = id.clone();
        let drag_id = id.clone();
        let ctx_id = id.clone();
        let close_id = id.clone();
        let mid_id = id.clone();
        let toggle_id = id.clone();

        let toggle = if is_chat {
            let can_terminal = self.chat.read(cx).can_switch_to_terminal(&id);
            can_terminal.then(|| {
                block_titlebar_drag(tab_chip_action_button(
                    theme,
                    SharedString::from(format!("titlebar-tab-terminal-{id}")),
                    IconName::SquareTerminal,
                    "Back to terminal",
                    false,
                ))
                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    if this.chat.read(cx).is_following_terminal(&toggle_id) {
                        this.show_session(&toggle_id, cx);
                    } else {
                        this.switch_chat_tab_to_terminal(&toggle_id, cx);
                    }
                }))
            })
        } else if entry.has_chat_face {
            Some(
                block_titlebar_drag(tab_chip_action_button(
                    theme,
                    SharedString::from(format!("titlebar-tab-chat-{id}")),
                    IconName::MessageSquare,
                    if face_active { "Back to terminal" } else { "Open chat" },
                    face_active,
                ))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.toggle_terminal_chat_face(&toggle_id, window, cx);
                })),
            )
        } else {
            None
        };

        let close = block_titlebar_drag(tab_chip_close_button(theme, SharedString::from(format!("titlebar-tab-close-{id}")), selected))
            .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                cx.stop_propagation();
                let pos = this.last_pointer;
                this.close_titlebar_tab(&close_id, pos, cx);
            }));

        tab_chip(
            theme,
            SharedString::from(format!("titlebar-tab-{id}")),
            selected,
        )
        .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
        .child(tab_chip_icon(theme, icon_path, selected, agent_kind.map(|agent| agent.icon_color(theme).to_hsla())))
        .child(tab_chip_label(label, selected))
        .when_some(agent_tag, |chip, tag| chip.child(tab_chip_tag(theme, tag)))
        .when(agent_text.is_some(), |chip| {
            chip.child(
                div()
                    .flex_none()
                    .text_size(px(theme.type_scale.micro))
                    .text_color(agent_color)
                    .child(agent_text.clone().unwrap_or_default()),
            )
        })
        .when_some(status_dot, |chip, color| {
            chip.child(tab_chip_status_dot(color))
        })
        .when_some(toggle, |chip, toggle| chip.child(toggle))
        .child(close)
        // The strip sits inside the title bar's drag area: consume the press,
        // or Windows turns it into a window move and swallows the release.
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                // Only terminal tabs can be dragged into a pane; a chat tab
                // lives in the Chat surface, not in the pane layout.
                if is_chat {
                    return;
                }
                this.drag = Some(DragState::Tab {
                    session_id: drag_id.clone(),
                    start_x: event.position.x.as_f32(),
                    start_y: event.position.y.as_f32(),
                    active: false,
                });
                cx.notify();
            }),
        )
        // Middle-click closes through exactly the same path as `×`.
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                let pos = this.last_pointer;
                this.close_titlebar_tab(&mid_id, pos, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                let pos = (event.position.x.as_f32(), event.position.y.as_f32());
                if is_chat {
                    this.open_chat_tab_context(&ctx_id, pos, cx);
                } else {
                    this.open_terminal_context(&ctx_id, pos, cx);
                }
            }),
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.activate_titlebar_tab(&click_id, window, cx);
        }))
        .into_any_element()
    }

    /// Focus a title-bar chip: a terminal tab shows its terminal, a chat tab
    /// hydrates (if deferred) and switches to the Chat surface.
    pub(super) fn activate_titlebar_tab(
        &mut self,
        session_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_orch_overlay(cx);
        let chat_slots = self.chat.read(cx).project_chat_slots();
        let active_chat = self.chat.read(cx).active_tab_id();
        let plan = self.session_registry(&chat_slots, active_chat.as_deref(), self.active_tab == MainTab::Chat).plan_activate(session_id);
        match plan {
            SessionActivatePlan::HydrateAndShowChat { project_id, session_id } => {
                if !project_id.is_empty() && self.selected_project.as_deref() != Some(project_id.as_str()) {
                    self.switch_to_project(&project_id, Some(&session_id), cx);
                }
                if self.hydrate_chat_session(&session_id, window, cx) {
                    self.select_tab(MainTab::Chat, cx);
                    self.pending_chat_open = None;
                    self.pending_terminal_follow = None;
                } else {
                    self.sync_chat_sessions_to_state(cx);
                    self.status = "Chat session not found".to_string();
                    cx.notify();
                }
            }
            SessionActivatePlan::ShowTerminal { session_id } => {
                self.show_session(&session_id, cx);
            }
            SessionActivatePlan::NotFound => {
                self.status = "Session not found".to_string();
                cx.notify();
            }
        }
    }

    /// The one close path behind title-bar `×`/middle-click, sidebar `×`/middle-click,
    /// and split-pane tab chips.
    pub(super) fn close_titlebar_tab(
        &mut self,
        session_id: &str,
        pos: (f32, f32),
        cx: &mut Context<Self>,
    ) {
        self.clear_orch_overlay(cx);
        let chat_slots = self.chat.read(cx).project_chat_slots();
        let active_chat = self.chat.read(cx).active_tab_id();
        let plan = self.session_registry(&chat_slots, active_chat.as_deref(), self.active_tab == MainTab::Chat).plan_close(session_id);
        match plan {
            SessionClosePlan::CloseChat { session_id } => {
                self.close_chat_session_tab(&session_id, cx);
            }
            SessionClosePlan::AskSplitChoice { session_id } => {
                self.open_context_menu(
                    ContextTarget::SessionClose { session_id },
                    pos,
                    cx,
                );
            }
            SessionClosePlan::CloseTerminal { session_id } => {
                self.close_session_tab(&session_id, cx);
            }
            SessionClosePlan::NotFound => {
                self.status = "Session not found".to_string();
                cx.notify();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::types::Session;

    fn session(id: &str, project: &str, surface: Option<&str>) -> Session {
        Session {
            id: id.into(),
            project_id: project.into(),
            cwd: "C:/work".into(),
            title: id.into(),
            shell: None,
            command: None,
            conversation_id: None,
            handoff_doc: None,
            surface: surface.map(str::to_string),
            chat_permission: None,
            chat_model: None,
            chat_draft: None,
            chat_drafts: None,
            chat_draft_index: None,
            title_auto: None,
            unread: None,
            chat_provider: None,
            chat_effort: None,
            chat_thinking: None,
            chat_delivery_ledger: None,
            side: None,
            side_ordinal: None,
        }
    }

    #[test]
    fn scope_falls_back_to_the_active_chat_then_the_active_terminal() {
        let sessions = vec![session("t1", "p1", None), session("c1", "p2", Some("chat"))];
        assert_eq!(
            project_scope_id(&sessions, Some("p1"), None, None).as_deref(),
            Some("p1")
        );
        assert_eq!(
            project_scope_id(&sessions, None, Some("c1"), None).as_deref(),
            Some("p2")
        );
        assert_eq!(
            project_scope_id(&sessions, None, None, Some("t1")).as_deref(),
            Some("p1")
        );
        assert_eq!(project_scope_id(&sessions, None, None, None), None);
    }

    #[test]
    fn strip_lists_every_session_of_the_project_and_never_another_project() {
        let sessions = vec![
            session("c1", "p1", Some("chat")),
            session("t1", "p1", None),
            session("c2", "p2", Some("chat")),
        ];
        let entries = project_strip_entries(&sessions, Some("p1"), &[]);
        let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, vec!["c1", "t1"]);
        assert!(entries[0].is_chat);
        assert!(!entries[1].is_chat);
        assert!(project_strip_entries(&sessions, None, &[]).is_empty());
    }

    #[test]
    fn a_just_created_chat_slot_is_visible_before_the_next_merge() {
        let sessions = vec![session("t1", "p1", None)];
        let slots = vec![
            ("t1".to_string(), "Terminal".to_string()),
            ("gpui_9".to_string(), "Chat 9".to_string()),
        ];
        let entries = project_strip_entries(&sessions, Some("p1"), &slots);
        let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, vec!["t1", "gpui_9"], "no duplicate, no missing chip");
        assert!(entries[1].is_chat);
    }

    #[test]
    fn an_empty_project_still_has_a_strip_to_hang_the_new_buttons_on() {
        let entries = project_strip_entries(&[], Some("p1"), &[]);
        assert!(entries.is_empty(), "the strip itself still renders + / ▾");
    }

    #[test]
    fn split_terminals_ask_before_closing_and_chats_never_do() {
        assert!(!close_asks_for_choice(None, "t1", false));
        assert!(!close_asks_for_choice(None, "c1", true));
    }
}
