//! Persisted shell settings for the GPUI app.
//!
//! The canonical shape is `mt_core::types::Settings` (the same struct the Tauri
//! shell writes to `workspace.json`). `SettingsState` is the ergonomic UI view of
//! it: it mirrors every field the settings panel can edit and preserves the rest
//! verbatim so a round-trip through `to_settings` never drops data.

use mt_core::types::{
    DefaultSurface, NotificationSettings, NotificationSound, PluginSettings, Settings as CoreSettings,
    Theme,
};
use mt_gpui_theme::GraphiteTheme;
use mt_gpui_shell::shell_settings as shell;

use crate::sound::SoundConfig;

pub use mt_gpui_shell::menu::{
    chat_width_from_slider, chat_width_to_slider, CHAT_WIDTH_FULL, CHAT_WIDTH_MAX, CHAT_WIDTH_MIN,
    CHAT_WIDTH_STEP, FONT_SIZE_MAX, FONT_SIZE_MIN, FONT_SIZE_STEP,
};
pub const DEFAULT_FONT_SIZE: f64 = 14.5;
pub const VOLUME_STEP: f64 = 5.0;
pub const SIDEBAR_WIDTH_MIN: f64 = 180.0;
pub const SIDEBAR_WIDTH_MAX: f64 = 640.0;
pub const SCROLLBACK_MAX: u32 = 100_000;

/// The two Graphite modes the shell switches between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppTheme {
    Dark,
    Light,
}

impl AppTheme {
    pub fn label(self) -> &'static str {
        shell::theme_label(self.to_theme())
    }

    pub fn toggled(self) -> Self {
        Self::from_theme(shell::toggle_theme(self.to_theme()))
    }

    pub fn graphite(self) -> &'static GraphiteTheme {
        shell::graphite_theme(self.to_theme())
    }

    pub fn to_theme(self) -> Theme {
        match self {
            AppTheme::Dark => Theme::Dark,
            AppTheme::Light => Theme::Light,
        }
    }

    pub fn from_theme(theme: Theme) -> Self {
        match theme {
            Theme::Dark => AppTheme::Dark,
            Theme::Light => AppTheme::Light,
        }
    }

    /// Plan B visual preview theme mirrors the shell's Graphite scheme.
    pub fn visual_theme(self) -> mt_gpui_visual::VisualTheme {
        match self {
            AppTheme::Dark => mt_gpui_visual::VisualTheme::Dark,
            AppTheme::Light => mt_gpui_visual::VisualTheme::Light,
        }
    }

    /// Standalone local browser window theme mirrors the shell's Graphite scheme.
    pub fn browser_theme(self) -> mt_gpui_browser::BrowserTheme {
        match self {
            AppTheme::Dark => mt_gpui_browser::BrowserTheme::Dark,
            AppTheme::Light => mt_gpui_browser::BrowserTheme::Light,
        }
    }

    /// Standalone Presentation Reviewer window theme mirrors the shell's Graphite scheme.
    pub fn reviewer_theme(self) -> mt_gpui_reviewer::ReviewerTheme {
        match self {
            AppTheme::Dark => mt_gpui_reviewer::ReviewerTheme::Dark,
            AppTheme::Light => mt_gpui_reviewer::ReviewerTheme::Light,
        }
    }
}

impl From<Theme> for AppTheme {
    fn from(theme: Theme) -> Self {
        AppTheme::from_theme(theme)
    }
}

impl From<AppTheme> for Theme {
    fn from(theme: AppTheme) -> Self {
        theme.to_theme()
    }
}

/// The shell's runtime view of `workspace.json` settings.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsState {
    pub theme: AppTheme,
    pub font_size: f64,
    pub scrollback: u32,
    pub sidebar_width: f64,
    pub sidebar_visible: bool,
    pub default_surface: DefaultSurface,
    pub chat_width: Option<f64>,
    pub shell: Option<String>,
    pub plugins: PluginSettings,
    pub notifications: NotificationSettings,
    pub chat_agent_host: bool,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self::from_settings(&CoreSettings::default())
    }
}

impl SettingsState {
    /// Build the shell state from persisted `mt_core::types::Settings`, clamping
    /// values exactly the way the store does.
    pub fn from_settings(settings: &CoreSettings) -> Self {
        let normalized = shell::normalize_settings(settings.clone());
        Self {
            theme: AppTheme::from_theme(normalized.theme),
            font_size: normalized.font_size,
            scrollback: normalized.scrollback,
            sidebar_width: normalized.sidebar_width,
            sidebar_visible: normalized.sidebar_visible,
            default_surface: normalized.default_surface,
            chat_width: normalized.chat_width,
            shell: normalized.shell,
            plugins: normalized.plugins,
            notifications: normalized.notifications,
            chat_agent_host: normalized.chat_agent_host,
        }
    }

    /// Convert back to the persisted shape. Unknown fields are preserved from
    /// the values loaded at startup; edited fields are normalized by the store.
    pub fn to_settings(&self) -> CoreSettings {
        shell::normalize_settings(CoreSettings {
            shell: self.shell.clone(),
            font_size: self.font_size,
            scrollback: self.scrollback,
            sidebar_width: self.sidebar_width,
            sidebar_visible: self.sidebar_visible,
            theme: self.theme.to_theme(),
            default_surface: self.default_surface,
            chat_width: self.chat_width,
            plugins: self.plugins.clone(),
            notifications: self.notifications.clone(),
            chat_agent_host: self.chat_agent_host,
        })
    }

    pub fn normalize(&mut self) {
        *self = Self::from_settings(&self.to_settings());
    }

    pub fn set_chat_agent_host(&mut self, enabled: bool) {
        self.chat_agent_host = enabled;
    }

    pub fn toggle_chat_agent_host(&mut self) {
        self.chat_agent_host = !self.chat_agent_host;
    }

    pub fn set_theme(&mut self, theme: AppTheme) {
        self.theme = theme;
    }

    pub fn toggle_theme(&mut self) {
        self.theme = self.theme.toggled();
    }

    pub fn set_font_size(&mut self, size: f64) {
        self.font_size = if size.is_finite() {
            size.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX)
        } else {
            DEFAULT_FONT_SIZE
        };
    }

    pub fn adjust_font_size(&mut self, delta: f64) {
        self.set_font_size(self.font_size + delta);
    }

    pub fn reset_font_size(&mut self) {
        self.set_font_size(DEFAULT_FONT_SIZE);
    }

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_visible = !self.sidebar_visible;
    }

    pub fn set_default_surface(&mut self, surface: DefaultSurface) {
        self.default_surface = surface;
    }

    /// Sound playback switches derived from the notification settings.
    pub fn sound_config(&self) -> SoundConfig {
        SoundConfig {
            enabled: self.notifications.enabled,
            muted: self.notifications.sound == NotificationSound::Mute,
        }
    }

    pub fn toggle_sound(&mut self) {
        self.notifications.enabled = !self.notifications.enabled;
    }

    pub fn toggle_mute(&mut self) {
        self.notifications.sound = if self.notifications.sound == NotificationSound::Mute {
            NotificationSound::Ding
        } else {
            NotificationSound::Mute
        };
    }

    pub fn set_notification_sound(&mut self, sound: NotificationSound) {
        self.notifications.sound = sound;
    }

    pub fn set_volume(&mut self, volume: f64) {
        self.notifications.volume = if volume.is_finite() {
            volume.clamp(0.0, 100.0)
        } else {
            NotificationSettings::default().volume
        };
    }

    pub fn adjust_volume(&mut self, delta: f64) {
        self.set_volume(self.notifications.volume + delta);
    }

    pub fn set_chat_width(&mut self, width: Option<f64>) {
        self.chat_width = match width {
            Some(width) if width.is_finite() => {
                Some(width.clamp(CHAT_WIDTH_MIN, CHAT_WIDTH_MAX))
            }
            _ => None,
        };
    }

    pub fn set_chat_width_slider(&mut self, position: f64) {
        self.chat_width = chat_width_from_slider(position);
    }

    pub fn chat_width_label(&self) -> String {
        match self.chat_width {
            Some(width) => format!("{} px", mt_gpui_shell::menu::format_number(width)),
            None => "Wide".to_string(),
        }
    }

    pub fn set_scrollback(&mut self, lines: u32) {
        self.scrollback = lines.min(SCROLLBACK_MAX);
    }

    pub fn set_sidebar_width(&mut self, width: f64) {
        self.sidebar_width = if width.is_finite() {
            width.clamp(SIDEBAR_WIDTH_MIN, SIDEBAR_WIDTH_MAX)
        } else {
            CoreSettings::default().sidebar_width
        };
    }

    /// Whether a plugin surface should be visible for these settings. Groups
    /// requires Bots (same rule as the old `pluginManifest` visibility).
    pub fn plugin_tab_visible(&self, tab: crate::app::MainTab) -> bool {
        use crate::app::MainTab;
        match tab {
            MainTab::Terminal | MainTab::Chat => true,
            MainTab::Bots => self.plugins.bots,
            MainTab::Groups => self.plugins.bots && self.plugins.groups,
            MainTab::Workflows => self.plugins.workflows,
        }
    }
}


impl From<&CoreSettings> for SettingsState {
    fn from(settings: &CoreSettings) -> Self {
        SettingsState::from_settings(settings)
    }
}

impl From<&SettingsState> for CoreSettings {
    fn from(state: &SettingsState) -> Self {
        state.to_settings()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn custom_core() -> CoreSettings {
        CoreSettings {
            shell: Some("C:\\Windows\\System32\\wsl.exe".into()),
            font_size: 17.5,
            scrollback: 25_000,
            sidebar_width: 320.0,
            sidebar_visible: false,
            theme: Theme::Light,
            default_surface: DefaultSurface::Tui,
            chat_width: Some(1200.0),
            plugins: PluginSettings {
                bots: false,
                groups: true,
                workflows: false,
                pptx_reviewer: false,
            },
            notifications: NotificationSettings {
                enabled: true,
                task_complete: false,
                needs_input: true,
                desktop: false,
                flash_window: true,
                sound: NotificationSound::TwoTone,
                volume: 35.0,
            },
            chat_agent_host: true,
        }
    }

    #[test]
    fn defaults_are_dark_with_sound_on() {
        let state = SettingsState::default();
        assert_eq!(state.theme, AppTheme::Dark);
        assert!(state.notifications.enabled);
        assert_eq!(state.notifications.sound, NotificationSound::Ding);
        assert!(state.sound_config().should_play());
        assert!(state.sidebar_visible);
        assert_eq!(state.default_surface, DefaultSurface::Chat);
        assert_eq!(state.font_size, DEFAULT_FONT_SIZE);
        assert!(state.chat_agent_host);
    }

    #[test]
    fn theme_toggles_between_dark_and_light() {
        let mut state = SettingsState::default();
        state.toggle_theme();
        assert_eq!(state.theme, AppTheme::Light);
        assert_eq!(state.theme.graphite().scheme, mt_gpui_theme::ColorScheme::Light);
        state.toggle_theme();
        assert_eq!(state.theme, AppTheme::Dark);
        assert_eq!(AppTheme::Dark.label(), "Dark");
        assert_eq!(AppTheme::Light.label(), "Light");
        assert_eq!(AppTheme::Dark.graphite().scheme, mt_gpui_theme::ColorScheme::Dark);
    }

    #[test]
    fn app_theme_maps_to_visual_preview_theme() {
        use mt_gpui_visual::VisualTheme;
        assert_eq!(AppTheme::Dark.visual_theme(), VisualTheme::Dark);
        assert_eq!(AppTheme::Light.visual_theme(), VisualTheme::Light);
        assert_eq!(AppTheme::Dark.to_theme(), Theme::Dark);
        assert_eq!(AppTheme::from_theme(Theme::Light), AppTheme::Light);
    }

    #[test]
    fn sound_switches_feed_the_sound_config() {
        let mut state = SettingsState::default();
        state.toggle_sound();
        assert!(!state.sound_config().should_play());
        state.toggle_sound();
        assert!(state.sound_config().should_play());
        state.toggle_mute();
        assert!(state.notifications.enabled);
        assert_eq!(state.notifications.sound, NotificationSound::Mute);
        assert!(state.sound_config().muted);
        assert!(!state.sound_config().should_play());
        state.toggle_mute();
        assert_eq!(state.notifications.sound, NotificationSound::Ding);
        state.set_theme(AppTheme::Light);
        assert_eq!(state.theme, AppTheme::Light);
    }

    #[test]
    fn mapping_round_trips_every_persisted_field() {
        let core = custom_core();
        let state = SettingsState::from_settings(&core);
        assert_eq!(state.theme, AppTheme::Light);
        assert_eq!(state.font_size, 17.5);
        assert_eq!(state.scrollback, 25_000);
        assert_eq!(state.sidebar_width, 320.0);
        assert!(!state.sidebar_visible);
        assert_eq!(state.default_surface, DefaultSurface::Tui);
        assert_eq!(state.chat_width, Some(1200.0));
        assert_eq!(state.shell.as_deref(), Some("C:\\Windows\\System32\\wsl.exe"));
        assert_eq!(state.plugins, core.plugins);
        assert_eq!(state.notifications, core.notifications);
        assert!(state.chat_agent_host);
        assert_eq!(state.to_settings(), core);
    }

    #[test]
    fn mapping_clamps_out_of_range_values() {
        let core = CoreSettings {
            font_size: 999.0,
            sidebar_width: 1.0,
            chat_width: Some(10.0),
            notifications: mt_core::types::NotificationSettings {
                volume: 400.0,
                ..mt_core::types::NotificationSettings::default()
            },
            ..CoreSettings::default()
        };
        let state = SettingsState::from_settings(&core);
        assert_eq!(state.font_size, FONT_SIZE_MAX);
        assert_eq!(state.sidebar_width, 180.0);
        assert_eq!(state.chat_width, Some(850.0));
        assert_eq!(state.notifications.volume, 100.0);
        assert_eq!(state.to_settings().font_size, FONT_SIZE_MAX);
    }

    #[test]
    fn font_size_steps_and_clamps() {
        let mut state = SettingsState::default();
        state.adjust_font_size(FONT_SIZE_STEP);
        assert_eq!(state.font_size, 15.0);
        for _ in 0..100 {
            state.adjust_font_size(10.0);
        }
        assert_eq!(state.font_size, FONT_SIZE_MAX);
        for _ in 0..100 {
            state.adjust_font_size(-10.0);
        }
        assert_eq!(state.font_size, FONT_SIZE_MIN);
        state.set_font_size(f64::NAN);
        assert_eq!(state.font_size, DEFAULT_FONT_SIZE);
        state.set_font_size(14.5);
        state.reset_font_size();
        assert_eq!(state.font_size, DEFAULT_FONT_SIZE);
    }

    #[test]
    fn sidebar_and_default_surface_toggle() {
        let mut state = SettingsState::default();
        state.toggle_sidebar();
        assert!(!state.sidebar_visible);
        state.set_default_surface(DefaultSurface::Tui);
        assert_eq!(state.default_surface, DefaultSurface::Tui);
        assert_eq!(state.to_settings().default_surface, DefaultSurface::Tui);
    }

    #[test]
    fn notification_fields_map_camel_case_wire_shape() {
        let mut state = SettingsState::default();
        state.notifications.task_complete = false;
        state.notifications.needs_input = false;
        state.notifications.desktop = false;
        state.notifications.flash_window = false;
        state.set_notification_sound(NotificationSound::Bong);
        state.set_volume(55.0);
        state.plugins.bots = false;
        let value = serde_json::to_value(state.to_settings()).unwrap();
        assert_eq!(value["fontSize"], json!(14.5));
        assert_eq!(value["sidebarVisible"], json!(true));
        assert_eq!(value["defaultSurface"], json!("chat"));
        assert_eq!(value["notifications"]["taskComplete"], json!(false));
        assert_eq!(value["notifications"]["needsInput"], json!(false));
        assert_eq!(value["notifications"]["desktop"], json!(false));
        assert_eq!(value["notifications"]["flashWindow"], json!(false));
        assert_eq!(value["notifications"]["sound"], json!("bong"));
        assert_eq!(value["notifications"]["volume"], json!(55.0));
        assert_eq!(value["plugins"]["bots"], json!(false));
    }

    #[test]
    fn volume_adjustment_clamps_and_rejects_non_finite() {
        let mut state = SettingsState::default();
        state.adjust_volume(VOLUME_STEP);
        assert_eq!(state.notifications.volume, 85.0);
        state.adjust_volume(500.0);
        assert_eq!(state.notifications.volume, 100.0);
        state.adjust_volume(-500.0);
        assert_eq!(state.notifications.volume, 0.0);
        state.set_volume(f64::NAN);
        assert_eq!(state.notifications.volume, 80.0);
    }

    #[test]
    fn chat_width_slider_maps_wide_and_clamped_widths() {
        assert_eq!(chat_width_to_slider(None), CHAT_WIDTH_FULL);
        assert_eq!(chat_width_to_slider(Some(1000.0)), 1000.0);
        assert_eq!(chat_width_to_slider(Some(10.0)), CHAT_WIDTH_MIN);
        assert_eq!(chat_width_to_slider(Some(9000.0)), CHAT_WIDTH_MAX);
        assert_eq!(chat_width_from_slider(CHAT_WIDTH_FULL), None);
        assert_eq!(chat_width_from_slider(1624.0), Some(1600.0));
        assert_eq!(chat_width_from_slider(850.0), Some(850.0));
        assert_eq!(chat_width_from_slider(f64::NAN), None);
    }

    #[test]
    fn chat_width_setter_clamps_and_labels() {
        let mut state = SettingsState::default();
        assert_eq!(state.chat_width_label(), "Wide");
        state.set_chat_width(Some(1200.0));
        assert_eq!(state.chat_width, Some(1200.0));
        assert_eq!(state.chat_width_label(), "1200 px");
        state.set_chat_width(Some(10.0));
        assert_eq!(state.chat_width, Some(850.0));
        state.set_chat_width_slider(CHAT_WIDTH_FULL);
        assert_eq!(state.chat_width, None);
        state.set_chat_width(Some(f64::NAN));
        assert_eq!(state.chat_width, None);
    }

    #[test]
    fn scrollback_and_sidebar_width_clamp_and_round_trip() {
        let mut state = SettingsState::default();
        state.set_scrollback(50_000);
        assert_eq!(state.scrollback, 50_000);
        state.set_scrollback(u32::MAX);
        assert_eq!(state.scrollback, SCROLLBACK_MAX);
        state.set_sidebar_width(1000.0);
        assert_eq!(state.sidebar_width, SIDEBAR_WIDTH_MAX);
        state.set_sidebar_width(10.0);
        assert_eq!(state.sidebar_width, SIDEBAR_WIDTH_MIN);
        state.set_sidebar_width(f64::NAN);
        assert_eq!(state.sidebar_width, CoreSettings::default().sidebar_width);
        let core = state.to_settings();
        let back = SettingsState::from_settings(&core);
        assert_eq!(back.scrollback, state.scrollback);
        assert_eq!(back.sidebar_width, state.sidebar_width);
    }

    #[test]
    fn plugin_visible_respects_groups_requiring_bots() {
        use crate::app::MainTab;
        let mut state = SettingsState::default();
        assert!(state.plugin_tab_visible(MainTab::Terminal));
        assert!(state.plugin_tab_visible(MainTab::Chat));
        assert!(state.plugin_tab_visible(MainTab::Bots));
        assert!(state.plugin_tab_visible(MainTab::Groups));
        assert!(state.plugin_tab_visible(MainTab::Workflows));
        state.plugins.bots = false;
        assert!(!state.plugin_tab_visible(MainTab::Bots));
        assert!(!state.plugin_tab_visible(MainTab::Groups));
        assert!(state.plugin_tab_visible(MainTab::Workflows));
        state.plugins.workflows = false;
        assert!(!state.plugin_tab_visible(MainTab::Workflows));
        state.plugins.bots = true;
        assert!(state.plugin_tab_visible(MainTab::Groups));
        state.plugins.groups = false;
        assert!(!state.plugin_tab_visible(MainTab::Groups));
    }

    #[test]
    fn system_sound_option_round_trips_and_builds_config() {
        let mut state = SettingsState::default();
        state.set_notification_sound(NotificationSound::System);
        assert_eq!(state.to_settings().notifications.sound, NotificationSound::System);
        assert!(state.sound_config().should_play());
        let plan = mt_gpui_shell::notifications::sound_plan(&state.notifications);
        assert!(plan.system_sound);
        assert!(plan.tone.is_none());
    }
}
