//! Bot thread tab chip, drawn with the app's shared tab chip so the Bots
//! surface's tabs look and behave exactly like the project's session tabs.

use gpui::prelude::*;
use gpui::{
    AnyElement, ClickEvent, Context, IntoElement, MouseButton, MouseDownEvent, SharedString,
};
use gpui_kit::assets::IconName;
use mt_gpui_theme::{
    tab_chip, tab_chip_close_button, tab_chip_icon, tab_chip_label, tab_chip_status_dot,
    tab_chip_tag, GraphiteTheme,
};
use mt_plugin_bots::types::{BotRecord, BotSessionRecord, BotSessionSource};

use crate::actions::BotsAction;
use crate::events::BotsViewEvent;
use crate::state::BotWorkspaceTab;
use crate::view::BotsView;

pub use crate::projection::{session_is_closable, sorted_active_sessions};

pub(crate) struct ThreadTabArgs<'a> {
    pub theme: GraphiteTheme,
    pub bot_id: &'a str,
    pub record_id: &'a str,
    pub title: &'a str,
    pub is_automation: bool,
    pub agent_tag: Option<&'a str>,
    pub selected: bool,
    pub is_main: bool,
    pub is_task: bool,
    pub archived: bool,
    pub dot: crate::projection::ThreadDotKind,
    pub closable: bool,
}

fn status_dot_color(args: &ThreadTabArgs<'_>) -> Option<gpui::Hsla> {
    crate::projection::thread_dot_hsla(args.theme, args.dot, args.is_task, false, false, false)
}
/// One bot thread tab, drawn with the app's shared tab chip.
/// - Main Coordinator tab is pinned leftmost with a Bot icon and is never closable.
/// - Task Thread tabs display a live worker status dot; `x` or middle-click archives them.
/// - Normal Chat tabs show an optional activity dot; `x` or middle-click deletes them.
pub(crate) fn render_thread_tab(args: ThreadTabArgs<'_>, cx: &mut Context<BotsView>) -> AnyElement {
    let theme = args.theme;
    let bot_id = args.bot_id.to_string();
    let record_id = args.record_id.to_string();
    let display_title = if args.title.trim().is_empty() {
        "Main".to_string()
    } else {
        args.title.to_string()
    };
    let selected = args.selected;
    let is_main = args.is_main;
    let archived = args.archived;
    let closable = args.closable && !is_main;
    let dot_color = status_dot_color(&args);

    let select_bot = bot_id.clone();
    let select_record = record_id.clone();
    let close_bot = bot_id.clone();
    let close_record = record_id.clone();
    let mid_bot = bot_id.clone();
    let mid_record = record_id.clone();

    let mut chip = tab_chip(
        &theme,
        SharedString::from(format!("bots-thread-tab-{record_id}")),
        selected,
    );
    if archived && !selected {
        chip = chip.opacity(0.72);
    }
    if is_main {
        chip = chip.child(tab_chip_icon(&theme, IconName::Bot.path(), selected, None));
    }
    if let Some(dot) = dot_color {
        chip = chip.child(tab_chip_status_dot(dot));
    }
    if args.is_automation {
        chip = chip.child(tab_chip_tag(&theme, "Auto"));
    }
    if let Some(tag) = args.agent_tag {
        chip = chip.child(tab_chip_tag(&theme, tag));
    }
    chip = chip.child(tab_chip_label(display_title, selected));

    // The strip lives in the window title bar's drag area: consume the press,
    // or Windows reads it as a caption drag and the click never arrives.
    chip = chip
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
            this.state.select_workspace_tab(BotWorkspaceTab::Chat);
            this.dispatch(
                BotsAction::SelectSession {
                    bot_id: select_bot.clone(),
                    session_id: select_record.clone(),
                },
                cx,
            );
            this.emit(BotsViewEvent::OpenBotChat {
                bot_id: select_bot.clone(),
                session_id: select_record.clone(),
            });
            this.flush_view_events();
            cx.notify();
        }));

    if closable {
        chip = chip
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    this.close_bot_session(&mid_bot, &mid_record, cx);
                }),
            )
            .child(
                tab_chip_close_button(
                    &theme,
                    SharedString::from(format!("bots-thread-tab-close-{record_id}")),
                    selected,
                )
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, _window, cx| {
                    cx.stop_propagation();
                    this.close_bot_session(&close_bot, &close_record, cx);
                })),
            );
    }

    chip.into_any_element()
}


pub(crate) fn session_role_badge(bot: &BotRecord, session: &BotSessionRecord) -> String {
    let is_main = bot.is_main_session(&session.id) || bot.is_main_session(&session.session_id);
    if is_main {
        "Main coordinator".to_string()
    } else if session.source == BotSessionSource::Task {
        match session.worker_status.as_deref() {
            Some(st) => format!("Task · {st}"),
            None => "Task".to_string(),
        }
    } else if session.automation_id.is_some() {
        "Automation".to_string()
    } else {
        "Chat".to_string()
    }
}

