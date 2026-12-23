//! Routing and safe composer injection for browser Design Mode element picks.

use gpui::{Context, Window};
use mt_gpui_browser::BrowserElementPick;

use super::{AppView, MainTab};

/// Resolution result for where a picked browser element should be injected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BrowserPickTarget {
    /// Inject into the currently open Bot thread chat inside the Bots surface.
    ActiveBotChat,
    /// Inject into an active regular Chat session (hydrating first if needed).
    ActiveChat { hydrate_session_id: Option<String> },
    /// No active Chat session exists; warn the user cleanly without crashing.
    NoActiveChat,
}

/// Pure target-resolution rule for browser Design Mode picks.
pub(super) fn resolve_browser_pick_target(
    active_tab: MainTab,
    active_is_bot: bool,
    active_tab_id: Option<&str>,
    active_chat_session: Option<&str>,
    chat_placeholder_id: Option<&str>,
    has_hydrated_session: impl Fn(&str) -> bool,
    has_workspace_chat_session: impl Fn(&str) -> bool,
) -> BrowserPickTarget {
    if active_tab == MainTab::Bots && active_is_bot && active_tab_id.is_some() {
        return BrowserPickTarget::ActiveBotChat;
    }

    if active_tab == MainTab::Chat && active_tab_id.is_some() {
        return BrowserPickTarget::ActiveChat {
            hydrate_session_id: None,
        };
    }

    if let Some(chat_id) = active_chat_session {
        if has_hydrated_session(chat_id) {
            return BrowserPickTarget::ActiveChat {
                hydrate_session_id: Some(chat_id.to_string()),
            };
        }
        if has_workspace_chat_session(chat_id) {
            return BrowserPickTarget::ActiveChat {
                hydrate_session_id: Some(chat_id.to_string()),
            };
        }
    }

    if !active_is_bot {
        if let Some(tab_id) = active_tab_id {
            if chat_placeholder_id != Some(tab_id) {
                return BrowserPickTarget::ActiveChat {
                    hydrate_session_id: None,
                };
            }
        }
    }

    BrowserPickTarget::NoActiveChat
}

impl AppView {
    pub(super) fn apply_browser_element_pick(
        &mut self,
        pick: BrowserElementPick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let active_is_bot = self.chat.read(cx).active_is_bot();
        let active_tab_id = self.chat.read(cx).active_tab_id();

        let target = resolve_browser_pick_target(
            self.active_tab,
            active_is_bot,
            active_tab_id.as_deref(),
            self.active_chat_session.as_deref(),
            self.chat_placeholder_id.as_deref(),
            |id| self.hydrated_chat_ids.contains(id),
            |id| {
                self.workspace
                    .state
                    .sessions
                    .iter()
                    .any(|s| s.id == id && s.surface.as_deref() == Some("chat"))
            },
        );

        match target {
            BrowserPickTarget::NoActiveChat => {
                let notice = "No active Chat — open or select a Chat first.";
                self.status = notice.to_string();
                self.set_toast(notice, true);
                mt_gpui_browser::notify_pick_feedback(false, notice, cx);
                false
            }
            BrowserPickTarget::ActiveBotChat => {
                self.inject_pick_into_active_chat(&pick, window, cx)
            }
            BrowserPickTarget::ActiveChat { hydrate_session_id } => {
                if let Some(sid) = hydrate_session_id {
                    if !self.hydrate_chat_session(&sid, window, cx) {
                        let notice = "Selected Chat is no longer available — open a Chat first.";
                        self.status = notice.to_string();
                        self.set_toast(notice, true);
                        mt_gpui_browser::notify_pick_feedback(false, notice, cx);
                        return false;
                    }
                }
                if self.active_tab != MainTab::Chat {
                    self.active_tab = MainTab::Chat;
                    self.clear_orch_overlay(cx);
                }
                self.inject_pick_into_active_chat(&pick, window, cx)
            }
        }
    }

    fn inject_pick_into_active_chat(
        &mut self,
        pick: &BrowserElementPick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = self.chat.update(cx, |c, cx| {
            c.attach_browser_element(
                &pick.attachment_name,
                &pick.png_bytes,
                &pick.markdown,
                window,
                cx,
            )
        });
        match result {
            Ok(()) => {
                let tag = &pick.element.tag;
                let msg = if pick.png_bytes.is_empty() {
                    pick.capture_note
                        .clone()
                        .unwrap_or_else(|| format!("Added <{tag}> context to Chat."))
                } else {
                    format!("Added <{tag}> screenshot & context to Chat.")
                };
                self.status = msg.clone();
                self.set_toast(msg.clone(), false);
                mt_gpui_browser::notify_pick_feedback(true, msg, cx);
                window.activate_window();
                true
            }
            Err(err) => {
                let msg = format!("Could not attach picked element to Chat: {err}");
                self.status = msg.clone();
                self.set_toast(msg.clone(), true);
                mt_gpui_browser::notify_pick_feedback(false, msg, cx);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_when_no_active_chat_and_only_untouched_placeholder_exists() {
        let target = resolve_browser_pick_target(
            MainTab::Terminal,
            false,
            Some("gpui_placeholder"),
            None,
            Some("gpui_placeholder"),
            |_| false,
            |_| false,
        );
        assert_eq!(target, BrowserPickTarget::NoActiveChat);

        let none_target = resolve_browser_pick_target(
            MainTab::Terminal,
            false,
            None,
            None,
            None,
            |_| false,
            |_| false,
        );
        assert_eq!(none_target, BrowserPickTarget::NoActiveChat);
    }

    #[test]
    fn allows_visible_chat_tab_even_when_fresh_placeholder() {
        let target = resolve_browser_pick_target(
            MainTab::Chat,
            false,
            Some("gpui_placeholder"),
            None,
            Some("gpui_placeholder"),
            |_| false,
            |_| false,
        );
        assert_eq!(
            target,
            BrowserPickTarget::ActiveChat {
                hydrate_session_id: None
            }
        );
    }

    #[test]
    fn routes_to_active_bot_chat_when_on_bots_surface() {
        let target = resolve_browser_pick_target(
            MainTab::Bots,
            true,
            Some("bot_thread_1"),
            None,
            None,
            |_| false,
            |_| false,
        );
        assert_eq!(target, BrowserPickTarget::ActiveBotChat);
    }

    #[test]
    fn hydrates_known_active_chat_session_from_terminal_tab() {
        let target = resolve_browser_pick_target(
            MainTab::Terminal,
            false,
            Some("gpui_placeholder"),
            Some("chat_42"),
            Some("gpui_placeholder"),
            |_| false,
            |id| id == "chat_42",
        );
        assert_eq!(
            target,
            BrowserPickTarget::ActiveChat {
                hydrate_session_id: Some("chat_42".to_string())
            }
        );
    }

    #[test]
    fn falls_back_to_no_active_chat_if_recorded_chat_id_missing() {
        let target = resolve_browser_pick_target(
            MainTab::Terminal,
            false,
            Some("gpui_placeholder"),
            Some("deleted_chat"),
            Some("gpui_placeholder"),
            |_| false,
            |_| false,
        );
        assert_eq!(target, BrowserPickTarget::NoActiveChat);
    }
}
