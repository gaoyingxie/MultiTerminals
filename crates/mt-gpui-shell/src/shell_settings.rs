//! Persistent shell settings built on `mt_core::types::Settings` and the
//! existing atomic `workspace.json` API.
//!
//! The GPUI shell reads and writes the same file the Tauri shell uses:
//! `mt_core::state_file::{load_state_from, save_state_to}` owns corruption
//! recovery (a bad file is moved aside, never silently overwritten), per-key
//! merging, BOM handling and the tmp+rename write. This module only supplies the
//! settings-shaped entry points and the clamping/theme labels the UI needs.
//!
//! Unknown JSON keys are dropped by serde because `mt_core::types::Settings` and
//! `PersistedState` are closed structs; that is a property of the shared types,
//! not something this layer can preserve without changing the wire format.

use std::path::{Path, PathBuf};

use mt_core::state_file::{load_state_from, save_state_to};
use mt_core::types::{DefaultSurface, Settings, Theme};
use mt_gpui_theme::{GraphiteTheme, DARK, LIGHT};

/// The result of loading settings from a state file.
#[derive(Debug, Clone)]
pub struct LoadedSettings {
    /// Always usable: missing, corrupt or partial files degrade to defaults.
    pub settings: Settings,
    /// Why the file could not be used, or `None` when it was read fine.
    pub problem: Option<String>,
    /// Where an unusable file was moved aside, if it existed.
    pub kept_as: Option<PathBuf>,
}

/// Read settings from `path` without writing the file.
pub fn load_settings(path: &Path) -> LoadedSettings {
    let outcome = load_state_from(path);
    LoadedSettings {
        settings: outcome.state.settings.normalized(),
        problem: outcome.problem,
        kept_as: outcome.kept_as,
    }
}

/// Read settings from the app's real `workspace.json` path.

/// Clamp and normalize a settings value the way the shell must before applying
/// or persisting it.
pub fn normalize_settings(settings: Settings) -> Settings {
    settings.normalized()
}

/// Write `settings` to `path`, preserving every other field of the state file
/// (projects, sessions, active ids, layouts and window bounds).
///
/// Returns the normalized settings that were actually written.
pub fn save_settings(path: &Path, settings: &Settings) -> Result<Settings, String> {
    let mut state = load_state_from(path).state;
    state.settings = settings.clone().normalized();
    let saved = state.settings.clone();
    match save_state_to(path, &state) {
        None => Ok(saved),
        Some(error) => Err(error),
    }
}


/// A tiny path-bound settings store for `mt-gpui-app`.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }


    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> LoadedSettings {
        load_settings(&self.path)
    }

    pub fn save(&self, settings: &Settings) -> Result<Settings, String> {
        save_settings(&self.path, settings)
    }

}

/// The Graphite palette for a persisted theme.
///
/// `mt_core::types::Theme` has only Dark/Light — there is deliberately no
/// "System" value because the shell cannot learn when Windows flips.
pub fn graphite_theme(theme: Theme) -> &'static GraphiteTheme {
    match theme {
        Theme::Dark => &DARK,
        Theme::Light => &LIGHT,
    }
}

/// The English label the settings menu shows for a theme.
pub fn theme_label(theme: Theme) -> &'static str {
    match theme {
        Theme::Dark => "Dark",
        Theme::Light => "Light",
    }
}

/// The other palette, for a theme toggle command.
pub fn toggle_theme(theme: Theme) -> Theme {
    match theme {
        Theme::Dark => Theme::Light,
        Theme::Light => Theme::Dark,
    }
}

/// The English label the settings menu shows for a default agent surface.
pub fn default_surface_label(surface: DefaultSurface) -> &'static str {
    match surface {
        DefaultSurface::Chat => "Chat",
        DefaultSurface::Tui => "Terminal",
    }
}


/// Chat zoom ratio from the shared font-size slider (old `applyChatZoom`):
/// the default 14.5px is 1.0x so untouched installs render unchanged.
pub fn chat_zoom_scale(font_size: f64) -> f32 {
    let base = Settings::default().font_size;
    let size = normalize_settings(Settings {
        font_size,
        ..Settings::default()
    })
    .font_size;
    (size / base) as f32
}


#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::state_file::load_state_from;
    use mt_core::types::{
        NotificationSettings, NotificationSound, PersistedState, PluginSettings, ProjectRecord,
        Session, WindowBounds,
    };
    use serde_json::json;
    use std::fs;
    use std::sync::OnceLock;
    use std::time::{SystemTime, UNIX_EPOCH};

    static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

    /// Point `mt_host::log` at a private directory once per test process so a
    /// corrupt-file test never appends to the developer's real app.log.
    fn test_log_dir() -> &'static PathBuf {
        LOG_DIR.get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("mt-gpui-shell-test-{}", std::process::id()));
            let _ = fs::create_dir_all(&dir);
            std::env::set_var("MT_USER_DATA_DIR", &dir);
            dir
        })
    }

    fn temp_file(name: &str) -> PathBuf {
        test_log_dir();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-shell-case-{}-{}-{stamp}",
            std::process::id(),
            name
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join("workspace.json")
    }

    fn custom_settings() -> Settings {
        Settings {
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
    fn a_missing_file_is_silently_defaults() {
        let path = temp_file("missing");
        let loaded = load_settings(&path);
        assert!(loaded.problem.is_none());
        assert!(loaded.kept_as.is_none());
        assert_eq!(loaded.settings, Settings::default());
    }

    #[test]
    fn a_corrupt_file_is_set_aside_and_defaults_returned() {
        let path = temp_file("corrupt");
        fs::write(&path, "{ not json at all").unwrap();
        let loaded = load_settings(&path);
        assert!(loaded.problem.is_some());
        assert!(loaded.kept_as.is_some());
        assert!(!path.exists(), "the bad file must be moved aside");
        assert_eq!(loaded.settings, Settings::default());
    }

    #[test]
    fn a_bom_is_not_corruption() {
        let path = temp_file("bom");
        fs::write(&path, "\u{feff}{\"settings\":{\"fontSize\":18},\"projects\":[]}").unwrap();
        let loaded = load_settings(&path);
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.settings.font_size, 18.0);
    }

    #[test]
    fn every_setting_round_trips_through_disk() {
        let path = temp_file("roundtrip");
        let expected = custom_settings();
        let saved = save_settings(&path, &expected).expect("save succeeds");
        assert_eq!(saved, expected);
        let loaded = load_settings(&path);
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.settings, expected);
    }

    #[test]
    fn save_preserves_projects_sessions_and_window() {
        let path = temp_file("preserve");
        let mut state = PersistedState::default();
        state.projects.push(ProjectRecord {
            id: "p_1".into(),
            name: "Project".into(),
            path: "C:\\work".into(),
            collapsed: true,
            workspace_id: Some(mt_core::types::DEFAULT_WORKSPACE_ID.into()),
        });
        state.sessions.push(Session {
            id: "s_1".into(),
            project_id: "p_1".into(),
            cwd: "C:\\work".into(),
            title: "PowerShell".into(),
            shell: None,
            command: None,
            conversation_id: None,
            handoff_doc: None,
            surface: None,
            chat_permission: None,
            chat_model: None,
            chat_draft: None,
            chat_drafts: None,
            chat_draft_index: None,
            title_auto: None,
            unread: Some(true),
                        chat_provider: None,
                        chat_effort: None,
                        chat_thinking: None,
                        chat_delivery_ledger: None,
                        side: None,
                        side_ordinal: None,
        });
        state.window = WindowBounds {
            x: Some(100.0),
            y: Some(50.0),
            width: 1440.0,
            height: 900.0,
            maximized: true,
            scale_factor: Some(1.5),
        };
        state.active_project_id = Some("p_1".into());
        state.active_session_id = Some("s_1".into());
        assert!(save_state_to(&path, &state).is_none());

        let next = Settings {
            theme: Theme::Light,
            font_size: 16.0,
            ..Settings::default()
        };
        save_settings(&path, &next).expect("save succeeds");

        let back = load_state_from(&path).state;
        assert_eq!(back.settings.theme, Theme::Light);
        assert_eq!(back.settings.font_size, 16.0);
        assert_eq!(back.projects.len(), 1);
        assert_eq!(back.sessions.len(), 1);
        assert_eq!(back.sessions[0].unread, Some(true));
        assert_eq!(back.active_project_id.as_deref(), Some("p_1"));
        assert_eq!(back.active_session_id.as_deref(), Some("s_1"));
        assert_eq!(back.window, state.window);
    }

    #[test]
    fn out_of_range_values_are_clamped_on_load() {
        let path = temp_file("clamp-load");
        fs::write(
            &path,
            r#"{
                "settings": {
                    "fontSize": -1,
                    "sidebarWidth": 1e9,
                    "scrollback": 4294967295,
                    "chatWidth": 1,
                    "notifications": { "volume": 400 }
                }
            }"#,
        )
        .unwrap();
        let settings = load_settings(&path).settings;
        assert_eq!(settings.font_size, 10.0);
        assert_eq!(settings.sidebar_width, 640.0);
        assert_eq!(settings.scrollback, 100_000);
        assert_eq!(settings.chat_width, Some(850.0));
        assert_eq!(settings.notifications.volume, 100.0);
    }

    #[test]
    fn save_clamps_direct_struct_values() {
        let path = temp_file("clamp-save");
        let settings = Settings {
            font_size: 999.0,
            sidebar_width: -5.0,
            scrollback: u32::MAX,
            chat_width: Some(9999.0),
            notifications: NotificationSettings {
                volume: -10.0,
                ..NotificationSettings::default()
            },
            ..Settings::default()
        };
        let saved = save_settings(&path, &settings).expect("save succeeds");
        assert_eq!(saved.font_size, 20.0);
        assert_eq!(saved.sidebar_width, 180.0);
        assert_eq!(saved.scrollback, 100_000);
        assert_eq!(saved.chat_width, Some(1600.0));
        assert_eq!(saved.notifications.volume, 0.0);
        assert_eq!(load_settings(&path).settings, saved);
    }

    #[test]
    fn non_finite_values_fall_back_to_defaults() {
        let settings = Settings {
            font_size: f64::NAN,
            sidebar_width: f64::INFINITY,
            chat_width: Some(f64::NAN),
            notifications: NotificationSettings {
                volume: f64::NAN,
                ..NotificationSettings::default()
            },
            ..Settings::default()
        };
        let normalized = normalize_settings(settings);
        let defaults = Settings::default();
        assert_eq!(normalized.font_size, defaults.font_size);
        assert_eq!(normalized.sidebar_width, defaults.sidebar_width);
        assert_eq!(normalized.chat_width, None);
        assert_eq!(normalized.notifications.volume, defaults.notifications.volume);
    }


    #[test]
    fn settings_store_round_trips_and_reports_its_path() {
        let path = temp_file("store");
        let store = SettingsStore::new(&path);
        assert_eq!(store.path(), path.as_path());
        let loaded = store.load();
        assert_eq!(loaded.settings, Settings::default());
        let settings = Settings {
            sidebar_visible: false,
            ..Settings::default()
        };
        store.save(&settings).unwrap();
        assert!(!store.load().settings.sidebar_visible);
    }

    #[test]
    fn theme_helpers_map_to_the_graphite_palettes() {
        assert_eq!(graphite_theme(Theme::Dark).scheme, mt_gpui_theme::ColorScheme::Dark);
        assert_eq!(graphite_theme(Theme::Light).scheme, mt_gpui_theme::ColorScheme::Light);
        assert_eq!(theme_label(Theme::Dark), "Dark");
        assert_eq!(theme_label(Theme::Light), "Light");
        assert_eq!(toggle_theme(Theme::Dark), Theme::Light);
        assert_eq!(toggle_theme(Theme::Light), Theme::Dark);
    }

    #[test]
    fn default_surface_labels_match_the_menu() {
        assert_eq!(default_surface_label(DefaultSurface::Chat), "Chat");
        assert_eq!(default_surface_label(DefaultSurface::Tui), "Terminal");
    }

    #[test]
    fn legacy_file_without_settings_gets_full_defaults() {
        let path = temp_file("legacy");
        fs::write(&path, r#"{"projects":[]}"#).unwrap();
        let settings = load_settings(&path).settings;
        assert_eq!(settings, Settings::default());
        assert_eq!(settings.notifications, NotificationSettings::default());
        assert_eq!(
            settings.plugins,
            PluginSettings {
                bots: true,
                groups: true,
                workflows: true,
                pptx_reviewer: true,
            }
        );
    }

    #[test]
    fn unknown_settings_keys_are_ignored_but_known_ones_survive() {
        // The shared Settings struct is closed, so unknown keys are dropped by
        // serde. Documenting that here keeps the limitation visible.
        let path = temp_file("unknown");
        fs::write(&path, r#"{"settings":{"fontSize":16,"futureKey":true}}"#).unwrap();
        let loaded = load_settings(&path);
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.settings.font_size, 16.0);
        save_settings(&path, &loaded.settings).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("futureKey"));
    }


    #[test]
    fn numeric_fields_accept_integers_and_floats_from_json() {
        let path = temp_file("numbers");
        fs::write(
            &path,
            r#"{"settings":{"fontSize":15,"sidebarWidth":320,"chatWidth":900,"notifications":{"volume":55}}}"#,
        )
        .unwrap();
        let settings = load_settings(&path).settings;
        assert_eq!(settings.font_size, 15.0);
        assert_eq!(settings.sidebar_width, 320.0);
        assert_eq!(settings.chat_width, Some(900.0));
        assert_eq!(settings.notifications.volume, 55.0);
    }

    #[test]
    fn save_creates_missing_parent_directories() {
        let path = temp_file("nested").parent().unwrap().join("a").join("b").join("workspace.json");
        let saved = save_settings(&path, &Settings::default()).expect("creates parent dirs");
        assert_eq!(saved, Settings::default());
        assert!(path.exists());
    }

    #[test]
    fn json_smoke_shape_uses_camel_case_keys() {
        // Stored files and the TypeScript side must keep speaking camelCase.
        let value = serde_json::to_value(custom_settings()).unwrap();
        assert_eq!(value["fontSize"], json!(17.5));
        assert_eq!(value["defaultSurface"], json!("tui"));
        assert_eq!(value["notifications"]["taskComplete"], json!(false));
        assert_eq!(value["notifications"]["flashWindow"], json!(true));
        assert_eq!(value["notifications"]["sound"], json!("two-tone"));
        assert_eq!(value["plugins"]["workflows"], json!(false));
    }
}

#[cfg(test)]
mod parity_extra_tests {
    use super::*;
    use crate::menu::{
        chat_width_from_slider, chat_width_to_slider, CHAT_WIDTH_FULL, CHAT_WIDTH_MAX,
        CHAT_WIDTH_MIN,
    };

    #[test]
    fn chat_width_slider_round_trip_wide_and_clamped() {
        assert_eq!(chat_width_to_slider(None), CHAT_WIDTH_FULL);
        assert_eq!(chat_width_from_slider(CHAT_WIDTH_FULL), None);
        assert_eq!(chat_width_to_slider(Some(500.0)), CHAT_WIDTH_MIN);
        assert_eq!(chat_width_to_slider(Some(2000.0)), CHAT_WIDTH_MAX);
        assert_eq!(chat_width_from_slider(1000.0), Some(1000.0));
    }

    #[test]
    fn chat_zoom_follows_shared_font_size() {
        assert!((chat_zoom_scale(14.5) - 1.0).abs() < 1e-6);
        assert!((chat_zoom_scale(29.0) - (20.0f32 / 14.5f32)).abs() < 1e-6);
        assert!((chat_zoom_scale(f64::NAN) - 1.0).abs() < 1e-6);
    }
}
