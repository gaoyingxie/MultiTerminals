//! Pure wiring between GPUI key/menu input and `mt-gpui-shell` models.
//!
//! Everything here is testable without a window: the exact modifier/key mapping
//! into `mt_gpui_shell::shortcuts`, the overlap rules that keep terminal/chat
//! typing and Escape intact, the flattened menu sections built from the shell
//! menu definitions, and the setting effects a menu row performs.

use gpui::Keystroke;
use mt_core::types::{DefaultSurface, NotificationSound};
use mt_gpui_shell::menu::MenuItem;
use mt_gpui_shell::shortcuts::{resolve, Key, KeyEvent, Modifiers, ShellAction};

use crate::app::MainTab;
use crate::context_menu::ShellEntry;
use crate::settings::{AppTheme, SettingsState};

/// Translate a logical key name (as GPUI prints it) into the shell key enum.
pub fn key_from_name(raw: &str) -> Option<Key> {
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "tab" => return Some(Key::Tab),
        "pageup" | "page_up" | "pgup" => return Some(Key::PageUp),
        "pagedown" | "page_down" | "pgdn" => return Some(Key::PageDown),
        "escape" | "esc" => return Some(Key::Escape),
        "enter" | "return" => return Some(Key::Enter),
        "=" | "+" | "equal" | "equals" | "plus" => return Some(Key::Equal),
        "-" | "minus" | "dash" => return Some(Key::Minus),
        "," | "comma" => return Some(Key::Comma),
        _ => {}
    }
    let mut chars = raw.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if c.is_ascii_alphabetic() {
        return Some(Key::Letter(c.to_ascii_uppercase()));
    }
    c.to_digit(10).map(|digit| Key::Digit(digit as u8))
}

/// Convert a GPUI keystroke to the shell's layout-independent key event.
pub fn key_event_from_keystroke(keystroke: &Keystroke) -> Option<KeyEvent> {
    let mods = Modifiers {
        ctrl: keystroke.modifiers.control,
        alt: keystroke.modifiers.alt,
        shift: keystroke.modifiers.shift,
        meta: keystroke.modifiers.platform,
    };
    let key = key_from_name(&keystroke.key)?;
    Some(KeyEvent::new(mods, key))
}

/// Resolve one GPUI keystroke against `mt_gpui_shell::shortcuts::BINDINGS`.
pub fn action_for_keystroke(keystroke: &Keystroke) -> Option<ShellAction> {
    key_event_from_keystroke(keystroke).and_then(|event| resolve(&event))
}

/// What the root key listener should do with a keystroke's resolved action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyIntercept {
    /// Stop propagation and run the shell action.
    Dispatch(ShellAction),
    /// Let the focused terminal/chat/input handle the key normally.
    Propagate,
}

/// Decide whether a shell binding should be intercepted before the focused
/// panel sees it.
///
/// - Escape is the terminal's interrupt key: only intercept it while an
///   overlay (menu/settings/update prompt) is open.
/// - Copy/Paste belong to the focused terminal/chat by default; the terminal
///   branch is handled explicitly so the shell can delegate, while chat/text
///   inputs keep their native Ctrl+V/Ctrl+C.
/// - Every other bound chord (Ctrl/Alt shortcuts) is a shell command and is
///   intercepted before a terminal can turn it into control bytes.
pub fn intercept_decision(
    action: Option<ShellAction>,
    overlays_open: bool,
    terminal_active: bool,
) -> KeyIntercept {
    match action {
        None => KeyIntercept::Propagate,
        Some(ShellAction::DismissOverlay) => {
            if overlays_open {
                KeyIntercept::Dispatch(ShellAction::DismissOverlay)
            } else {
                KeyIntercept::Propagate
            }
        }
        Some(action @ (ShellAction::Paste | ShellAction::CopySelection)) => {
            if terminal_active {
                KeyIntercept::Dispatch(action)
            } else {
                KeyIntercept::Propagate
            }
        }
        // Ctrl+F belongs to bash/vim/readline when the terminal is active; only
        // Chat uses Ctrl+F for its in-page find bar (matches 0.9.91).
        Some(ShellAction::Find) => {
            if terminal_active {
                KeyIntercept::Propagate
            } else {
                KeyIntercept::Dispatch(ShellAction::Find)
            }
        }
        // Ctrl+- is readline/emacs undo (0x1f) in terminals; don't steal it
        // while typing in an active terminal.
        Some(ShellAction::ZoomOut) => {
            if terminal_active {
                KeyIntercept::Propagate
            } else {
                KeyIntercept::Dispatch(ShellAction::ZoomOut)
            }
        }
        Some(action) => KeyIntercept::Dispatch(action),
    }
}

/// Cycle the main tab bar with wrap-around.
pub fn cycle_tab(current: MainTab, backward: bool) -> MainTab {
    let all = MainTab::ALL;
    let index = all
        .iter()
        .position(|tab| *tab == current)
        .unwrap_or(0);
    let len = all.len();
    let next = if backward {
        (index + len - 1) % len
    } else {
        (index + 1) % len
    };
    all[next]
}


/// Stable prefix for a shell choice row (`settings.terminal.shell:<path>`).
pub const TERMINAL_SHELL_PREFIX: &str = "settings.terminal.shell:";

/// The `Terminal >` submenu migrated from the removed right-hand settings drawer.
pub fn terminal_menu(settings: &SettingsState, shells: &[ShellEntry]) -> MenuItem {
    let mut shell_rows = vec![MenuItem::checkable(
        "settings.terminal.shell-default",
        "System default",
        settings.shell.is_none(),
        None,
    )];
    shell_rows.extend(shells.iter().map(|shell| {
        MenuItem::checkable(
            &format!("{TERMINAL_SHELL_PREFIX}{}", shell.path),
            &shell.label,
            settings.shell.as_deref() == Some(shell.path.as_str()),
            None,
        )
    }));
    MenuItem::submenu(
        "settings.terminal",
        "Terminal",
        vec![
            MenuItem::submenu("settings.terminal.default-shell", "Default shell", shell_rows),
            MenuItem::readout(
                crate::menu_ui::SCROLLBACK_MENU_ID,
                "Scrollback",
                format!("{} lines", settings.scrollback),
            ),
            MenuItem::checkable(
                "settings.chat-agent-host",
                "Background chat keepalive",
                settings.chat_agent_host,
                None,
            ),
        ],
    )
}

/// What clicking a menu row (or choosing its stable id) does.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuEffect {
    Dispatch(ShellAction),
    SetTheme(AppTheme),
    SetDefaultSurface(DefaultSurface),
    SetShell(Option<String>),
    SetFontSize(f64),
    SetChatWidth(Option<f64>),
    SetVolume(f64),
    ToggleNotificationsEnabled,
    ToggleTaskComplete,
    ToggleNeedsInput,
    ToggleDesktop,
    ToggleFlashWindow,
    SetSound(NotificationSound),
    PreviewNotification,
    ToggleBots,
    ToggleGroups,
    ToggleWorkflows,
    ToggleChatAgentHost,
    TogglePptxReviewer,
    /// A read-only/info row or a submenu header.
    None,
}

/// Map a menu row id (and optional action) to the operation it performs.
pub fn menu_effect_for(id: &str, action: Option<ShellAction>) -> MenuEffect {
    if let Some(action) = action {
        return MenuEffect::Dispatch(action);
    }
    if id == "settings.terminal.shell-default" {
        return MenuEffect::SetShell(None);
    }
    if let Some(path) = id.strip_prefix(TERMINAL_SHELL_PREFIX) {
        return MenuEffect::SetShell(Some(path.to_string()));
    }
    match id {
        "settings.theme-dark" => MenuEffect::SetTheme(AppTheme::Dark),
        "settings.theme-light" => MenuEffect::SetTheme(AppTheme::Light),
        "settings.surface-chat" => MenuEffect::SetDefaultSurface(DefaultSurface::Chat),
        "settings.surface-tui" => MenuEffect::SetDefaultSurface(DefaultSurface::Tui),
        "notify.enabled" => MenuEffect::ToggleNotificationsEnabled,
        "notify.task-complete" => MenuEffect::ToggleTaskComplete,
        "notify.needs-input" => MenuEffect::ToggleNeedsInput,
        "notify.desktop" => MenuEffect::ToggleDesktop,
        "notify.flash" => MenuEffect::ToggleFlashWindow,
        "notify.sound-system" => MenuEffect::SetSound(NotificationSound::System),
        "notify.sound-ding" => MenuEffect::SetSound(NotificationSound::Ding),
        "notify.sound-two-tone" => MenuEffect::SetSound(NotificationSound::TwoTone),
        "notify.sound-bong" => MenuEffect::SetSound(NotificationSound::Bong),
        "notify.sound-mute" => MenuEffect::SetSound(NotificationSound::Mute),
        "notify.preview" => MenuEffect::PreviewNotification,
        "plugins.bots" => MenuEffect::ToggleBots,
        "plugins.groups" => MenuEffect::ToggleGroups,
        "plugins.workflows" => MenuEffect::ToggleWorkflows,
        "settings.chat-agent-host" => MenuEffect::ToggleChatAgentHost,
        "plugins.pptx-reviewer" => MenuEffect::TogglePptxReviewer,
        _ => MenuEffect::None,
    }
}

/// Map a slider row id + new slider position onto its setting effect. The menu
/// sliders (font size px, chat width px/wide, volume %) are the only rows that
/// live-apply without closing the menu.
pub fn menu_effect_for_value(id: &str, value: f64) -> Option<MenuEffect> {
    match id {
        "settings.font-size" => Some(MenuEffect::SetFontSize(value)),
        "settings.chat-width" => Some(MenuEffect::SetChatWidth(
            crate::settings::chat_width_from_slider(value),
        )),
        "notify.volume" => Some(MenuEffect::SetVolume(value)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers as GpuiModifiers;
    use mt_gpui_shell::shortcuts::BINDINGS;

    fn stroke(mods: GpuiModifiers, key: &str) -> Keystroke {
        Keystroke {
            modifiers: mods,
            key: key.to_string(),
            key_char: None,
        }
    }

    fn ctrl() -> GpuiModifiers {
        GpuiModifiers {
            control: true,
            ..Default::default()
        }
    }

    fn ctrl_shift() -> GpuiModifiers {
        GpuiModifiers {
            control: true,
            shift: true,
            ..Default::default()
        }
    }

    #[test]
    fn ctrl_letter_resolves_to_new_terminal() {
        assert_eq!(
            action_for_keystroke(&stroke(ctrl(), "t")),
            Some(ShellAction::NewTerminal)
        );
    }

    #[test]
    fn ctrl_shift_t_resolves_to_new_chat() {
        assert_eq!(
            action_for_keystroke(&stroke(ctrl_shift(), "t")),
            Some(ShellAction::NewChat)
        );
    }

    #[test]
    fn ctrl_tab_and_page_keys_resolve_to_tab_navigation() {
        assert_eq!(
            action_for_keystroke(&stroke(ctrl(), "tab")),
            Some(ShellAction::NextTab)
        );
        assert_eq!(
            action_for_keystroke(&stroke(ctrl_shift(), "tab")),
            Some(ShellAction::PrevTab)
        );
        assert_eq!(
            action_for_keystroke(&stroke(ctrl(), "pagedown")),
            Some(ShellAction::NextTab)
        );
        assert_eq!(
            action_for_keystroke(&stroke(ctrl(), "pageup")),
            Some(ShellAction::PrevTab)
        );
    }

    #[test]
    fn ctrl_digits_select_projects() {
        for digit in 1..=9u8 {
            assert_eq!(
                action_for_keystroke(&stroke(ctrl(), &digit.to_string())),
                Some(ShellAction::SelectProject(digit))
            );
        }
    }

    #[test]
    fn every_shell_binding_round_trips_through_gpui_keystroke_names() {
        for binding in BINDINGS {
            let mods = GpuiModifiers {
                control: binding.shortcut.mods.ctrl,
                alt: binding.shortcut.mods.alt,
                shift: binding.shortcut.mods.shift,
                platform: binding.shortcut.mods.meta,
                ..Default::default()
            };
            let name = match binding.shortcut.key {
                Key::Letter(c) => c.to_ascii_lowercase().to_string(),
                Key::Digit(d) => d.to_string(),
                Key::Tab => "tab".to_string(),
                Key::PageUp => "pageup".to_string(),
                Key::PageDown => "pagedown".to_string(),
                Key::Escape => "escape".to_string(),
                Key::Enter => "enter".to_string(),
                Key::Equal => "=".to_string(),
                Key::Minus => "-".to_string(),
                Key::Comma => ",".to_string(),
            };
            assert_eq!(
                action_for_keystroke(&stroke(mods, &name)),
                Some(binding.action),
                "binding {} failed",
                binding.shortcut
            );
        }
    }

    #[test]
    fn plain_typing_is_never_intercepted() {
        let plain = GpuiModifiers::default();
        for key in ["a", "t", "1", "=", "-", ",", "tab", "enter"] {
            assert_eq!(action_for_keystroke(&stroke(plain, key)), None, "{key}");
        }
    }

    #[test]
    fn extra_modifiers_do_not_partially_match() {
        let ctrl_alt = GpuiModifiers {
            control: true,
            alt: true,
            ..Default::default()
        };
        assert_eq!(action_for_keystroke(&stroke(ctrl_alt, "t")), None);
        assert_eq!(action_for_keystroke(&stroke(ctrl(), "d")), None);
    }

    #[test]
    fn escape_propagates_to_terminal_when_no_overlay_is_open() {
        let action = action_for_keystroke(&stroke(GpuiModifiers::default(), "escape"));
        assert_eq!(action, Some(ShellAction::DismissOverlay));
        assert_eq!(
            intercept_decision(action, false, true),
            KeyIntercept::Propagate
        );
        assert_eq!(
            intercept_decision(action, true, true),
            KeyIntercept::Dispatch(ShellAction::DismissOverlay)
        );
    }

    #[test]
    fn paste_is_dispatched_in_terminal_and_propagated_in_chat() {
        let action = action_for_keystroke(&stroke(ctrl(), "v"));
        assert_eq!(action, Some(ShellAction::Paste));
        assert_eq!(
            intercept_decision(action, false, true),
            KeyIntercept::Dispatch(ShellAction::Paste)
        );
        assert_eq!(
            intercept_decision(action, false, false),
            KeyIntercept::Propagate
        );
    }

    #[test]
    fn ctrl_shift_c_copy_is_dispatched_only_for_terminal() {
        let action = action_for_keystroke(&stroke(ctrl_shift(), "c"));
        assert_eq!(action, Some(ShellAction::CopySelection));
        assert_eq!(
            intercept_decision(action, false, true),
            KeyIntercept::Dispatch(ShellAction::CopySelection)
        );
        assert_eq!(
            intercept_decision(action, false, false),
            KeyIntercept::Propagate
        );
    }

    #[test]
    fn shell_chords_are_intercepted_even_when_terminal_is_focused() {
        let action = action_for_keystroke(&stroke(ctrl(), "t"));
        assert_eq!(
            intercept_decision(action, false, true),
            KeyIntercept::Dispatch(ShellAction::NewTerminal)
        );
        let action = action_for_keystroke(&stroke(ctrl(), "b"));
        assert_eq!(
            intercept_decision(action, false, true),
            KeyIntercept::Dispatch(ShellAction::ToggleSidebar)
        );
    }

    #[test]
    fn tab_cycling_wraps_in_both_directions() {
        assert_eq!(cycle_tab(MainTab::Terminal, false), MainTab::Chat);
        assert_eq!(cycle_tab(MainTab::Workflows, false), MainTab::Terminal);
        assert_eq!(cycle_tab(MainTab::Terminal, true), MainTab::Workflows);
        assert_eq!(cycle_tab(MainTab::Chat, true), MainTab::Terminal);
    }

    #[test]
    fn key_names_accept_punctuation_and_named_keys() {
        assert_eq!(key_from_name("Tab"), Some(Key::Tab));
        assert_eq!(key_from_name("escape"), Some(Key::Escape));
        assert_eq!(key_from_name("="), Some(Key::Equal));
        assert_eq!(key_from_name("+"), Some(Key::Equal));
        assert_eq!(key_from_name("-"), Some(Key::Minus));
        assert_eq!(key_from_name(","), Some(Key::Comma));
        assert_eq!(key_from_name("f"), Some(Key::Letter('F')));
        assert_eq!(key_from_name("7"), Some(Key::Digit(7)));
        assert_eq!(key_from_name("f13"), None);
    }


    #[test]
    fn menu_effect_dispatches_actions_and_setting_rows() {
        assert_eq!(
            menu_effect_for("file.new-terminal", Some(ShellAction::NewTerminal)),
            MenuEffect::Dispatch(ShellAction::NewTerminal)
        );
        assert_eq!(
            menu_effect_for("settings.theme-dark", None),
            MenuEffect::SetTheme(AppTheme::Dark)
        );
        assert_eq!(
            menu_effect_for("settings.theme-light", None),
            MenuEffect::SetTheme(AppTheme::Light)
        );
        assert_eq!(
            menu_effect_for("settings.surface-tui", None),
            MenuEffect::SetDefaultSurface(DefaultSurface::Tui)
        );
        assert_eq!(
            menu_effect_for("settings.surface-chat", None),
            MenuEffect::SetDefaultSurface(DefaultSurface::Chat)
        );
    }

    #[test]
    fn terminal_menu_exposes_shell_choices_and_scrollback() {
        let mut settings = SettingsState::default();
        settings.shell = Some("C:\\shells\\pwsh.exe".into());
        settings.scrollback = 25_000;
        let shells = vec![
            ShellEntry {
                path: "C:\\shells\\pwsh.exe".into(),
                label: "PowerShell 7".into(),
            },
            ShellEntry {
                path: "C:\\shells\\bash.exe".into(),
                label: "Git Bash".into(),
            },
        ];
        let item = terminal_menu(&settings, &shells);
        assert_eq!(item.id, "settings.terminal");
        assert_eq!(item.label, "Terminal");
        assert_eq!(item.submenu.len(), 3);

        let default_shell = &item.submenu[0];
        assert_eq!(default_shell.label, "Default shell");
        assert_eq!(default_shell.submenu.len(), 3);
        assert_eq!(default_shell.submenu[0].label, "System default");
        assert_eq!(default_shell.submenu[0].checked, Some(false));
        assert_eq!(default_shell.submenu[1].label, "PowerShell 7");
        assert_eq!(default_shell.submenu[1].checked, Some(true));
        assert_eq!(default_shell.submenu[2].label, "Git Bash");
        assert_eq!(default_shell.submenu[2].checked, Some(false));

        let scrollback = &item.submenu[1];
        assert_eq!(scrollback.id, crate::menu_ui::SCROLLBACK_MENU_ID);
        let keepalive = &item.submenu[2];
        assert_eq!(keepalive.id, "settings.chat-agent-host");
        assert_eq!(keepalive.label, "Background chat keepalive");
        assert_eq!(keepalive.checked, Some(true));
        assert_eq!(scrollback.value.as_deref(), Some("25000 lines"));
    }

    #[test]
    fn menu_effect_maps_terminal_shell_choices() {
        assert_eq!(
            menu_effect_for("settings.terminal.shell-default", None),
            MenuEffect::SetShell(None)
        );
        assert_eq!(
            menu_effect_for("settings.terminal.shell:C:\\Windows\\System32\\wsl.exe", None),
            MenuEffect::SetShell(Some("C:\\Windows\\System32\\wsl.exe".into()))
        );
    }

    #[test]
    fn menu_effect_maps_chat_agent_host_toggle() {
        assert_eq!(
            menu_effect_for("settings.chat-agent-host", None),
            MenuEffect::ToggleChatAgentHost
        );
    }

    #[test]
    fn menu_effect_maps_notification_rows() {
        assert_eq!(
            menu_effect_for("notify.enabled", None),
            MenuEffect::ToggleNotificationsEnabled
        );
        assert_eq!(
            menu_effect_for("notify.task-complete", None),
            MenuEffect::ToggleTaskComplete
        );
        assert_eq!(
            menu_effect_for("notify.needs-input", None),
            MenuEffect::ToggleNeedsInput
        );
        assert_eq!(
            menu_effect_for("notify.desktop", None),
            MenuEffect::ToggleDesktop
        );
        assert_eq!(
            menu_effect_for("notify.flash", None),
            MenuEffect::ToggleFlashWindow
        );
        assert_eq!(
            menu_effect_for("notify.sound-bong", None),
            MenuEffect::SetSound(NotificationSound::Bong)
        );
        assert_eq!(
            menu_effect_for("notify.sound-mute", None),
            MenuEffect::SetSound(NotificationSound::Mute)
        );
        assert_eq!(
            menu_effect_for("notify.preview", None),
            MenuEffect::PreviewNotification
        );
    }

    #[test]
    fn menu_effect_maps_plugin_rows_and_ignores_unknown_or_info() {
        assert_eq!(menu_effect_for("plugins.bots", None), MenuEffect::ToggleBots);
        assert_eq!(
            menu_effect_for("plugins.groups", None),
            MenuEffect::ToggleGroups
        );
        assert_eq!(
            menu_effect_for("plugins.workflows", None),
            MenuEffect::ToggleWorkflows
        );
        assert_eq!(
            menu_effect_for("plugins.pptx-reviewer", None),
            MenuEffect::TogglePptxReviewer
        );
        assert_eq!(menu_effect_for("settings.version", None), MenuEffect::None);
        assert_eq!(menu_effect_for("settings.theme", None), MenuEffect::None);
        assert_eq!(menu_effect_for("does.not.exist", None), MenuEffect::None);
    }


    #[test]
    fn menu_effect_covers_slider_rows_for_font_chat_width_and_volume() {
        assert_eq!(
            menu_effect_for_value("settings.font-size", 16.0),
            Some(MenuEffect::SetFontSize(16.0))
        );
        assert_eq!(
            menu_effect_for_value("settings.chat-width", 1000.0),
            Some(MenuEffect::SetChatWidth(Some(1000.0)))
        );
        assert_eq!(
            menu_effect_for_value("settings.chat-width", 1625.0),
            Some(MenuEffect::SetChatWidth(None))
        );
        assert_eq!(
            menu_effect_for_value("notify.volume", 35.0),
            Some(MenuEffect::SetVolume(35.0))
        );
        assert_eq!(menu_effect_for_value("settings.theme", 1.0), None);
    }

    #[test]
    fn menu_effect_maps_every_sound_choice_including_system() {
        assert_eq!(
            menu_effect_for("notify.sound-system", None),
            MenuEffect::SetSound(NotificationSound::System)
        );
        assert_eq!(
            menu_effect_for("notify.sound-ding", None),
            MenuEffect::SetSound(NotificationSound::Ding)
        );
        assert_eq!(
            menu_effect_for("notify.sound-two-tone", None),
            MenuEffect::SetSound(NotificationSound::TwoTone)
        );
        assert_eq!(
            menu_effect_for("notify.sound-bong", None),
            MenuEffect::SetSound(NotificationSound::Bong)
        );
        assert_eq!(
            menu_effect_for("notify.sound-mute", None),
            MenuEffect::SetSound(NotificationSound::Mute)
        );
    }

    #[test]
    fn menu_effect_dispatches_check_updates_and_toggles() {
        assert_eq!(
            menu_effect_for("settings.check-updates", Some(ShellAction::CheckForUpdates)),
            MenuEffect::Dispatch(ShellAction::CheckForUpdates)
        );
        assert_eq!(
            menu_effect_for("notify.flash", None),
            MenuEffect::ToggleFlashWindow
        );
    }

    #[test]
    fn find_and_zoom_out_propagate_in_active_terminal() {
        // P1-4 + P1-5 regressions: Ctrl+F and Ctrl+- must reach bash/vim/readline
        // when the terminal is active, while Ctrl+F still dispatches in Chat.
        assert_eq!(
            intercept_decision(Some(ShellAction::Find), false, true),
            KeyIntercept::Propagate
        );
        assert_eq!(
            intercept_decision(Some(ShellAction::Find), false, false),
            KeyIntercept::Dispatch(ShellAction::Find)
        );
        assert_eq!(
            intercept_decision(Some(ShellAction::ZoomOut), false, true),
            KeyIntercept::Propagate
        );
        assert_eq!(
            intercept_decision(Some(ShellAction::ZoomOut), false, false),
            KeyIntercept::Dispatch(ShellAction::ZoomOut)
        );
        // When settings/overlay is open, terminal_active is false so Ctrl+V propagates.
        assert_eq!(
            intercept_decision(Some(ShellAction::Paste), true, false),
            KeyIntercept::Propagate
        );
    }

    #[test]
    fn ctrl_shift_b_resolves_to_open_browser_and_intercepts() {
        let action = action_for_keystroke(&stroke(ctrl_shift(), "b"));
        assert_eq!(action, Some(ShellAction::OpenBrowser));
        assert_eq!(
            intercept_decision(action, false, true),
            KeyIntercept::Dispatch(ShellAction::OpenBrowser)
        );
    }

    #[test]
    fn ctrl_shift_o_resolves_to_open_pptx_reviewer_and_intercepts() {
        let action = action_for_keystroke(&stroke(ctrl_shift(), "o"));
        assert_eq!(action, Some(ShellAction::OpenPptxReviewer));
        assert_eq!(
            intercept_decision(action, false, true),
            KeyIntercept::Dispatch(ShellAction::OpenPptxReviewer)
        );
    }
}
