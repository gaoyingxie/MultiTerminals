//! Typed English menu definitions for the GPUI desktop shell.
//!
//! The labels and structure mirror the 0.9.9 menus (`app.ts` settings menu and
//! terminal context menu) where one exists, plus a standard desktop menu bar
//! (File / Edit / View / Window / Help) the GPUI shell will render with
//! `gpui-component::PopupMenu` or its own menu bar. Everything here is plain
//! data: no GPUI types, no callbacks. Rows that pick a value carry a stable `id`
//! and a `checked` mark; rows that dispatch a shell command carry a
//! [`ShellAction`].

use mt_core::types::{
    DefaultSurface, NotificationSettings, NotificationSound, PluginSettings, Settings, Theme,
};

use crate::notifications::{SoundOption, SOUND_OPTIONS};
use crate::shell_settings::{default_surface_label, theme_label};
use crate::shortcuts::{hint_for, ShellAction};

/// Font-size slider bounds/steps from 0.9.9 `app.ts`.
pub const FONT_SIZE_MIN: f64 = 10.0;
pub const FONT_SIZE_MAX: f64 = 20.0;
pub const FONT_SIZE_STEP: f64 = 0.5;

/// Chat-width slider bounds/steps from 0.9.9 `app.ts`. The extra top step
/// `CHAT_WIDTH_FULL` (1625) means "Wide" (no cap, stored as `None`).
pub const CHAT_WIDTH_MIN: f64 = 850.0;
pub const CHAT_WIDTH_MAX: f64 = 1600.0;
pub const CHAT_WIDTH_STEP: f64 = 25.0;
pub const CHAT_WIDTH_FULL: f64 = CHAT_WIDTH_MAX + CHAT_WIDTH_STEP;


pub fn chat_width_to_slider(width: Option<f64>) -> f64 {
    match width {
        None => CHAT_WIDTH_FULL,
        Some(width) if width.is_finite() => width.clamp(CHAT_WIDTH_MIN, CHAT_WIDTH_MAX),
        Some(_) => CHAT_WIDTH_FULL,
    }
}

pub fn chat_width_from_slider(position: f64) -> Option<f64> {
    if !position.is_finite() || position >= CHAT_WIDTH_FULL {
        return None;
    }
    Some(position.clamp(CHAT_WIDTH_MIN, CHAT_WIDTH_MAX))
}

/// What a row does. Missing means the row is a label, a slider/readout or a choice
/// handled by its stable `id` (e.g. a checked theme entry).
#[derive(Debug, Clone, PartialEq)]
pub struct MenuItem {
    /// Stable id, also what a menu implementation selects/anchors on.
    pub id: String,
    pub label: String,
    pub action: Option<ShellAction>,
    /// Right-aligned shortcut hint, e.g. `Ctrl+T`.
    pub shortcut: Option<String>,
    /// Current value for a readout/slider row (`14.5 px`, `Wide`, `80%`).
    pub value: Option<String>,
    /// Tick for a choice out of a set.
    pub checked: Option<bool>,
    /// Draw a hairline above this row.
    pub group_start: bool,
    /// A label rather than a command (the version row).
    pub info: bool,
    pub submenu: Vec<MenuItem>,
}

impl MenuItem {
    fn base(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            action: None,
            shortcut: None,
            value: None,
            checked: None,
            group_start: false,
            info: false,
            submenu: Vec::new(),
        }
    }

    pub fn command(id: &str, label: &str, action: ShellAction) -> Self {
        Self {
            shortcut: hint_for(action),
            action: Some(action),
            ..Self::base(id, label)
        }
    }

    pub fn info(id: &str, label: impl Into<String>) -> Self {
        Self {
            info: true,
            ..Self::base(id, label)
        }
    }

    pub fn checkable(
        id: &str,
        label: &str,
        checked: bool,
        action: Option<ShellAction>,
    ) -> Self {
        Self {
            checked: Some(checked),
            shortcut: action.and_then(hint_for),
            action,
            ..Self::base(id, label)
        }
    }

    pub fn readout(id: &str, label: &str, value: impl Into<String>) -> Self {
        Self {
            value: Some(value.into()),
            ..Self::base(id, label)
        }
    }

    pub fn submenu(id: &str, label: &str, items: Vec<MenuItem>) -> Self {
        Self {
            submenu: items,
            ..Self::base(id, label)
        }
    }

    pub fn group_start(mut self) -> Self {
        self.group_start = true;
        self
    }

}


/// The gear settings menu, in the same order and with the same English labels as
/// `app.ts`'s `openSettingsMenu`.
pub fn settings_menu(settings: &Settings, version: &str) -> Vec<MenuItem> {
    let mut items = vec![
        MenuItem::submenu(
            "settings.theme",
            "Theme",
            vec![
                theme_item(Theme::Dark, settings.theme),
                theme_item(Theme::Light, settings.theme),
            ],
        ),
        MenuItem::submenu(
            "settings.default-surface",
            "Agent tabs open in",
            vec![
                surface_item(DefaultSurface::Chat, settings.default_surface),
                surface_item(DefaultSurface::Tui, settings.default_surface),
            ],
        ),
        MenuItem::readout(
            "settings.font-size",
            "Font size",
            format!("{} px", format_number(settings.font_size)),
        ),
        MenuItem::readout(
            "settings.chat-width",
            "Chat width",
            match settings.chat_width {
                Some(width) => format!("{} px", format_number(width)),
                None => "Wide".to_string(),
            },
        ),
        MenuItem::submenu(
            "settings.notifications",
            "Notifications",
            notification_menu(&settings.notifications),
        ),
    ];

    items.push(
        MenuItem::submenu("settings.plugins", "Plugins", plugin_menu(&settings.plugins))
            .group_start(),
    );
    items.push(
        MenuItem::command("settings.check-updates", "Check for updates", ShellAction::CheckForUpdates)
            .group_start(),
    );
    items.push(MenuItem::info("settings.version", format!("Version {version}")));
    items
}

fn theme_item(theme: Theme, current: Theme) -> MenuItem {
    MenuItem::checkable(
        &format!("settings.theme-{}", theme.name()),
        theme_label(theme),
        theme == current,
        None,
    )
}

fn surface_item(surface: DefaultSurface, current: DefaultSurface) -> MenuItem {
    let name = match surface {
        DefaultSurface::Chat => "chat",
        DefaultSurface::Tui => "tui",
    };
    MenuItem::checkable(
        &format!("settings.surface-{name}"),
        default_surface_label(surface),
        surface == current,
        None,
    )
}

/// The notification submenu from `notificationMenu()` in `app.ts`.
pub fn notification_menu(settings: &NotificationSettings) -> Vec<MenuItem> {
    let sound_items = SOUND_OPTIONS
        .iter()
        .map(|option| sound_item(*option, settings.sound))
        .collect();
    vec![
        MenuItem::checkable(
            "notify.enabled",
            "Notifications",
            settings.enabled,
            None,
        ),
        MenuItem::checkable(
            "notify.task-complete",
            "When a task finishes",
            settings.task_complete,
            None,
        )
        .group_start(),
        MenuItem::checkable(
            "notify.needs-input",
            "When it needs an answer",
            settings.needs_input,
            None,
        ),
        MenuItem::checkable("notify.desktop", "Desktop toast", settings.desktop, None)
            .group_start(),
        MenuItem::checkable(
            "notify.flash",
            "Flash the taskbar",
            settings.flash_window,
            None,
        ),
        MenuItem::submenu("notify.sound", "Sound", sound_items),
        MenuItem::readout(
            "notify.volume",
            "Volume",
            format!("{}%", format_number(settings.volume)),
        ),
        MenuItem::base("notify.preview", "Send a test notification").group_start(),
    ]
}

fn sound_item(option: SoundOption, current: NotificationSound) -> MenuItem {
    MenuItem::checkable(
        &format!("notify.sound-{}", sound_id(option.sound)),
        option.label,
        option.sound == current,
        None,
    )
}

fn sound_id(sound: NotificationSound) -> &'static str {
    match sound {
        NotificationSound::System => "system",
        NotificationSound::Ding => "ding",
        NotificationSound::TwoTone => "two-tone",
        NotificationSound::Bong => "bong",
        NotificationSound::Mute => "mute",
    }
}

/// The plugin toggles, mirroring the settings menu's `pluginSubmenu`.
pub fn plugin_menu(settings: &PluginSettings) -> Vec<MenuItem> {
    vec![
        MenuItem::checkable("plugins.bots", "Bots", settings.bots, None),
        MenuItem::checkable(
            "plugins.groups",
            if settings.bots {
                "Groups"
            } else {
                "Groups (requires Bots)"
            },
            settings.bots && settings.groups,
            None,
        ),
        MenuItem::checkable("plugins.workflows", "Workflows", settings.workflows, None),
        MenuItem::checkable(
            "plugins.pptx-reviewer",
            "Presentation Reviewer",
            settings.pptx_reviewer,
            None,
        ),
    ]
}

/// The right-click menu for a terminal tab, mirroring `openTerminalMenu`.
///
/// `in_layout` gates the split rows (a sidebar row for another project has no
/// pane); `has_chat` and `chat_is_open` switch Open chat / Back to terminal;
/// `has_view` gates Continue in a new session; `has_others` gates Close others.
pub fn terminal_context_menu(
    in_layout: bool,
    has_chat: bool,
    chat_is_open: bool,
    has_view: bool,
    has_others: bool,
) -> Vec<MenuItem> {
    let mut items = Vec::new();
    if in_layout {
        items.push(MenuItem::submenu(
            "tab.split",
            "Split terminal",
            vec![
                MenuItem::command("tab.split-right", "Split right", ShellAction::SplitRight),
                MenuItem::command("tab.split-down", "Split down", ShellAction::SplitDown),
            ],
        ));
    }
    if has_chat {
        items.push(MenuItem::base(
            "tab.chat",
            if chat_is_open {
                "Back to terminal"
            } else {
                "Open chat"
            },
        ));
    }
    if has_view {
        items.push(MenuItem::base(
            "tab.handoff",
            "Continue in a new session…",
        ));
    }
    items.push(
        MenuItem::command("tab.close", "Close", ShellAction::CloseTab).group_start(),
    );
    if has_others {
        items.push(MenuItem::base("tab.close-others", "Close others"));
    }
    items
}

/// Format a slider/settings number without a trailing `.0` (`14.5`, `80`).
pub fn format_number(value: f64) -> String {
    if value.is_finite() && value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;


    #[test]
    fn settings_menu_matches_the_renderer_order_and_labels() {
        let settings = Settings::default();
        let menu = settings_menu(&settings, "0.9.9");
        let labels: Vec<&str> = menu.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Theme",
                "Agent tabs open in",
                "Font size",
                "Chat width",
                "Notifications",
                "Plugins",
                "Check for updates",
                "Version 0.9.9",
            ]
        );
        assert!(menu.last().unwrap().info);
    }

    #[test]
    fn settings_menu_checks_the_current_theme_and_surface() {
        let settings = Settings {
            theme: Theme::Light,
            default_surface: DefaultSurface::Tui,
            ..Settings::default()
        };
        let menu = settings_menu(&settings, "0.9.9");
        let theme = menu.iter().find(|item| item.id == "settings.theme").unwrap();
        assert_eq!(theme.submenu.len(), 2);
        assert_eq!(theme.submenu[0].label, "Dark");
        assert_eq!(theme.submenu[0].checked, Some(false));
        assert_eq!(theme.submenu[1].label, "Light");
        assert_eq!(theme.submenu[1].checked, Some(true));

        let surface = menu
            .iter()
            .find(|item| item.id == "settings.default-surface")
            .unwrap();
        assert_eq!(surface.submenu.len(), 2);
        assert_eq!(surface.submenu[0].label, "Chat");
        assert_eq!(surface.submenu[0].checked, Some(false));
        assert_eq!(surface.submenu[1].label, "Terminal");
        assert_eq!(surface.submenu[1].checked, Some(true));
    }

    #[test]
    fn settings_menu_formats_font_chat_width_and_volume_readouts() {
        let mut settings = Settings::default();
        assert_eq!(
            settings_menu(&settings, "1")[2].value.as_deref(),
            Some("14.5 px")
        );
        assert_eq!(settings_menu(&settings, "1")[3].value.as_deref(), Some("Wide"));
        settings.chat_width = Some(900.0);
        assert_eq!(
            settings_menu(&settings, "1")[3].value.as_deref(),
            Some("900 px")
        );
        let notifications = notification_menu(&settings.notifications);
        let volume = notifications
            .iter()
            .find(|item| item.id == "notify.volume")
            .unwrap();
        assert_eq!(volume.value.as_deref(), Some("80%"));
    }

    #[test]
    fn notification_menu_checks_every_switch_and_sound() {
        let settings = NotificationSettings {
            enabled: false,
            task_complete: false,
            needs_input: false,
            desktop: false,
            flash_window: false,
            sound: NotificationSound::TwoTone,
            ..NotificationSettings::default()
        };
        let items = notification_menu(&settings);
        let get = |id: &str| items.iter().find(|item| item.id == id).unwrap();
        assert_eq!(get("notify.enabled").checked, Some(false));
        assert_eq!(get("notify.task-complete").checked, Some(false));
        assert_eq!(get("notify.needs-input").checked, Some(false));
        assert_eq!(get("notify.desktop").checked, Some(false));
        assert_eq!(get("notify.flash").checked, Some(false));
        let sound = get("notify.sound");
        assert_eq!(sound.submenu.len(), 5);
        let labels: Vec<&str> = sound.submenu.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            ["Windows default", "Ding", "Two-tone", "Bong", "None"]
        );
        let checked: Vec<bool> = sound
            .submenu
            .iter()
            .map(|item| item.checked.unwrap())
            .collect();
        assert_eq!(checked, [false, false, true, false, false]);
        assert_eq!(
            get("notify.preview").label,
            "Send a test notification"
        );
        assert!(get("notify.preview").action.is_none());
    }

    #[test]
    fn plugin_menu_disables_groups_when_bots_is_off() {
        let on = plugin_menu(&PluginSettings::default());
        let labels: Vec<&str> = on.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["Bots", "Groups", "Workflows", "Presentation Reviewer"]);
        assert_eq!(on[1].checked, Some(true));
        assert_eq!(on[3].checked, Some(true));

        let off = plugin_menu(&PluginSettings {
            bots: false,
            groups: true,
            workflows: false,
            pptx_reviewer: false,
        });
        assert_eq!(off[0].checked, Some(false));
        assert_eq!(off[1].label, "Groups (requires Bots)");
        assert_eq!(off[1].checked, Some(false));
        assert_eq!(off[2].checked, Some(false));
        assert_eq!(off[3].checked, Some(false));
    }

    #[test]
    fn terminal_context_menu_gates_rows_by_availability() {
        let full = terminal_context_menu(true, true, false, true, true);
        let labels: Vec<&str> = full.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Split terminal",
                "Open chat",
                "Continue in a new session…",
                "Close",
                "Close others",
            ]
        );
        let split = &full[0].submenu;
        assert_eq!(split[0].label, "Split right");
        assert_eq!(split[0].shortcut.as_deref(), Some("Ctrl+Shift+D"));
        assert_eq!(split[1].label, "Split down");
        assert_eq!(split[1].shortcut.as_deref(), Some("Alt+Shift+D"));
        assert_eq!(full[3].shortcut.as_deref(), Some("Ctrl+Shift+W"));

        let minimal = terminal_context_menu(false, false, false, false, false);
        let labels: Vec<&str> = minimal.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(labels, ["Close"]);

        let open_chat = terminal_context_menu(false, true, true, false, false);
        assert_eq!(open_chat[0].label, "Back to terminal");
    }

    #[test]
    fn format_number_drops_only_trailing_zero_fraction() {
        assert_eq!(format_number(14.5), "14.5");
        assert_eq!(format_number(20.0), "20");
        assert_eq!(format_number(80.0), "80");
        assert_eq!(format_number(0.0), "0");
    }

}
