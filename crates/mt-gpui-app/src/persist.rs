//! Settings persistence with explicit path injection and launch isolation.
//!
//! Normal desktop runs write back to the real `workspace.json` through
//! `mt_gpui_shell::shell_settings::SettingsStore`. Smoke runs (`--smoke`),
//! `MT_HEADLESS=1` runs and unit tests never touch the real user data directory:
//! `SettingsPersistence::for_launch` returns an in-memory store for them, and
//! `startup_workspace_path` points at a private temp path instead of the real
//! state file.

use std::path::{Path, PathBuf};

use mt_core::types::Settings as CoreSettings;
use mt_gpui_shell::shell_settings::SettingsStore;

use crate::settings::SettingsState;

/// Path-bound settings persistence. `store == None` means in-memory only.
#[derive(Debug, Clone)]
pub struct SettingsPersistence {
    store: Option<SettingsStore>,
}

impl SettingsPersistence {
    /// Keep settings in memory only (never writes any file).
    pub fn in_memory() -> Self {
        Self { store: None }
    }

    /// Persist to an explicit injected path (unit tests use a temp file).
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            store: Some(SettingsStore::new(path)),
        }
    }

    /// Launch-time choice: smoke runs always stay in-memory; headless runs stay
    /// in-memory unless an explicit `MT_USER_DATA_DIR` was supplied so headless
    /// integration tests can exercise real `workspace.json` persistence.
    pub fn for_launch(smoke: bool, headless: bool, state_path: impl Into<PathBuf>) -> Self {
        Self::for_launch_with_override(
            smoke,
            headless,
            std::env::var_os("MT_USER_DATA_DIR").is_some(),
            state_path,
        )
    }

    pub fn for_launch_with_override(
        smoke: bool,
        headless: bool,
        has_explicit_data_dir: bool,
        state_path: impl Into<PathBuf>,
    ) -> Self {
        if smoke || (headless && !has_explicit_data_dir) {
            Self::in_memory()
        } else {
            Self::at(state_path)
        }
    }

    pub fn is_persistent(&self) -> bool {
        self.store.is_some()
    }

    pub fn path(&self) -> Option<&Path> {
        self.store.as_ref().map(|store| store.path())
    }

    /// Load settings from the injected file, or defaults for in-memory mode.
    pub fn load(&self) -> SettingsState {
        match &self.store {
            Some(store) => SettingsState::from_settings(&store.load().settings),
            None => SettingsState::default(),
        }
    }

    /// Save through the shell store (atomic tmp + rename, preserves other
    /// workspace fields). In-memory mode returns the normalized settings.
    pub fn save(&self, state: &SettingsState) -> Result<CoreSettings, String> {
        let settings = state.to_settings();
        match &self.store {
            Some(store) => store.save(&settings),
            None => Ok(settings),
        }
    }

    /// Persist the whole workspace state (projects, workspaces, sessions,
    /// layouts, active ids, settings, window bounds) through `save_state_to`.
    /// In-memory (smoke/headless/test) mode succeeds without touching disk.
    pub fn save_state(&self, state: &mt_core::types::PersistedState) -> Result<(), String> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let path = store.path();
        // `save_state_to` writes the fixed PersistedState shape; keep any extra
        // top-level keys the loaded file carried so a save never drops them.
        let extras = extra_top_level_fields(path);
        if let Some(error) = mt_core::state_file::save_state_to(path, state) {
            return Err(error);
        }
        if extras.is_empty() {
            return Ok(());
        }
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut value: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if let Some(map) = value.as_object_mut() {
            for (key, extra) in extras {
                map.insert(key, extra);
            }
        }
        let text = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
        mt_core::fs_atomic::atomic_write(path, text.as_bytes()).map_err(|e| e.to_string())
    }
}

/// Top-level keys in an existing workspace.json that `PersistedState` does not
/// model. Legacy `layout` is deliberately excluded (migrated, never written
/// back). Unreadable/corrupt files contribute nothing.
fn extra_top_level_fields(path: &Path) -> Vec<(String, serde_json::Value)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    const KNOWN: &[&str] = &[
        "version",
        "workspaces",
        "projects",
        "sessions",
        "activeProjectId",
        "activeSessionId",
        "layouts",
        "layout",
        "settings",
        "window",
    ];
    map.iter()
        .filter(|(key, _)| !KNOWN.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Where a launch should read its workspace from. Smoke runs always use a
/// private temp path; headless runs use a private temp path unless an explicit
/// `MT_USER_DATA_DIR` was provided by the caller.
pub fn startup_workspace_path(smoke: bool, headless: bool, real_path: impl Into<PathBuf>) -> PathBuf {
    startup_workspace_path_with_override(
        smoke,
        headless,
        std::env::var_os("MT_USER_DATA_DIR").is_some(),
        real_path,
    )
}

pub fn startup_workspace_path_with_override(
    smoke: bool,
    headless: bool,
    has_explicit_data_dir: bool,
    real_path: impl Into<PathBuf>,
) -> PathBuf {
    if smoke || (headless && !has_explicit_data_dir) {
        std::env::temp_dir()
            .join(format!("mt-gpui-isolated-{}", std::process::id()))
            .join("workspace.json")
    } else {
        real_path.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::state_file::{load_state_from, save_state_to};
    use mt_core::types::{
        NotificationSound, PersistedState, ProjectRecord, Session, Theme, WindowBounds,
    };
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_file(tag: &str) -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-persist-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("workspace.json")
    }

    #[test]
    fn launch_persistence_is_in_memory_for_smoke_and_headless() {
        for (smoke, headless) in [(true, false), (false, true), (true, true)] {
            let persistence = SettingsPersistence::for_launch_with_override(
                smoke,
                headless,
                false,
                temp_file("never-created"),
            );
            assert!(!persistence.is_persistent());
            assert_eq!(persistence.path(), None);
        }
        let live_path = temp_file("live-path");
        let live = SettingsPersistence::for_launch(false, false, live_path.clone());
        assert!(live.is_persistent());
        assert_eq!(live.path(), Some(live_path.as_path()));
    }

    #[test]
    fn in_memory_save_never_touches_disk() {
        let persistence = SettingsPersistence::in_memory();
        let state = SettingsState {
            theme: crate::settings::AppTheme::Light,
            font_size: 18.0,
            ..SettingsState::default()
        };
        let saved = persistence.save(&state).expect("in-memory save");
        assert_eq!(saved.theme, Theme::Light);
        assert_eq!(saved.font_size, 18.0);
        let loaded = persistence.load();
        // In-memory mode only carries the model in the caller; load returns defaults.
        assert_eq!(loaded, SettingsState::default());
    }

    #[test]
    fn injected_store_round_trips_and_preserves_workspace_fields() {
        let path = temp_file("roundtrip");
        let mut seeded = PersistedState::default();
        seeded.projects.push(ProjectRecord {
            id: "p_1".into(),
            name: "Project".into(),
            path: "C:\\work".into(),
            collapsed: true,
            workspace_id: Some(mt_core::types::DEFAULT_WORKSPACE_ID.into()),
        });
        seeded.sessions.push(Session {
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
        seeded.active_project_id = Some("p_1".into());
        seeded.active_session_id = Some("s_1".into());
        seeded.window = WindowBounds {
            x: Some(10.0),
            y: Some(20.0),
            width: 1440.0,
            height: 900.0,
            maximized: true,
            scale_factor: Some(1.25),
        };
        assert!(save_state_to(&path, &seeded).is_none());

        let persistence = SettingsPersistence::at(&path);
        let mut state = persistence.load();
        state.theme = crate::settings::AppTheme::Light;
        state.font_size = 16.0;
        state.sidebar_visible = false;
        state.notifications.sound = NotificationSound::TwoTone;
        state.notifications.volume = 40.0;
        let saved = persistence.save(&state).expect("save succeeds");
        assert_eq!(saved.font_size, 16.0);

        let back = load_state_from(&path).state;
        assert_eq!(back.settings.theme, Theme::Light);
        assert_eq!(back.settings.font_size, 16.0);
        assert!(!back.settings.sidebar_visible);
        assert_eq!(back.settings.notifications.sound, NotificationSound::TwoTone);
        assert_eq!(back.settings.notifications.volume, 40.0);
        assert_eq!(back.projects.len(), 1);
        assert_eq!(back.sessions.len(), 1);
        assert_eq!(back.window, seeded.window);
        assert_eq!(back.active_project_id.as_deref(), Some("p_1"));
        assert_eq!(back.active_session_id.as_deref(), Some("s_1"));
        assert_eq!(back.sessions[0].unread, Some(true));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn save_failure_reports_the_reason() {
        let dir = std::env::temp_dir().join(format!(
            "mt-gpui-persist-fail-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("blocker");
        fs::write(&blocker, "not a directory").unwrap();
        let path = blocker.join("workspace.json");
        let persistence = SettingsPersistence::at(&path);
        let error = persistence
            .save(&SettingsState::default())
            .expect_err("saving under a file must fail");
        assert!(!error.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_path_is_private_for_smoke_and_headless() {
        let real = PathBuf::from("C:\\Users\\demo\\AppData\\Roaming\\MultiTerminals\\workspace.json");
        let isolated = startup_workspace_path(true, false, real.clone());
        assert_ne!(isolated, real);
        assert!(isolated.starts_with(std::env::temp_dir()));
        let isolated_headless = startup_workspace_path(false, true, real.clone());
        assert!(isolated_headless.starts_with(std::env::temp_dir()));
        assert_eq!(startup_workspace_path(false, false, real.clone()), real);
    }
    #[test]
    fn save_state_preserves_unknown_top_level_fields_and_drops_legacy_layout() {
        let path = temp_file("extras");
        fs::write(
            &path,
            r#"{"version":1,"futureKey":{"a":1},"layout":{"kind":"leaf"},"projects":[],"workspaces":[{"id":"w_default","name":"default","collapsed":false}]}"#,
        )
        .unwrap();
        let persistence = SettingsPersistence::at(&path);
        let state = PersistedState::default();
        persistence.save_state(&state).unwrap();
        let raw: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["futureKey"]["a"], 1);
        assert!(raw.get("layout").is_none());
        assert!(raw.get("projects").is_some());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn save_state_round_trips_layouts_and_active_ids() {
        let path = temp_file("full-state");
        let mut state = PersistedState {
            active_project_id: Some("p_1".into()),
            active_session_id: Some("s_1".into()),
            ..PersistedState::default()
        };
        state.layouts.insert(
            "p_1".into(),
            serde_json::json!({
                "tree": {"kind": "leaf", "tabs": ["s_1"], "active": "s_1"},
                "focus": "s_1"
            }),
        );
        let persistence = SettingsPersistence::at(&path);
        persistence.save_state(&state).unwrap();
        let back = load_state_from(&path).state;
        assert_eq!(back.active_project_id.as_deref(), Some("p_1"));
        assert_eq!(back.active_session_id.as_deref(), Some("s_1"));
        assert_eq!(back.layouts["p_1"]["focus"], "s_1");
        assert_eq!(back.layouts["p_1"]["tree"]["tabs"][0], "s_1");
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn headless_with_explicit_user_data_dir_persists_to_injected_path() {
        // P1-1 regression: MT_HEADLESS=1 + explicit MT_USER_DATA_DIR must read
        // and write that private directory instead of dropping persistence.
        let path = temp_file("headless-override");
        let persisted = SettingsPersistence::for_launch_with_override(false, true, true, &path);
        assert!(persisted.is_persistent());
        assert_eq!(
            startup_workspace_path_with_override(false, true, true, &path),
            path
        );
        let isolated = SettingsPersistence::for_launch_with_override(false, true, false, &path);
        assert!(!isolated.is_persistent());
        assert_ne!(
            startup_workspace_path_with_override(false, true, false, &path),
            path
        );
        // Smoke always stays isolated regardless of explicit data dir.
        let smoke = SettingsPersistence::for_launch_with_override(true, true, true, &path);
        assert!(!smoke.is_persistent());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

}
