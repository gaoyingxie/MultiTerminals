//! Reading and writing `workspace.json` — ported from the Electron main process at
//! the Tauri cutover.
//!
//! These two functions are where this app loses data, and the failures they handle
//! are the ones nobody sees. Two specific failure modes are handled here rather
//! than by the caller:
//!
//!   - A file that will not parse is MOVED ASIDE before defaults are returned.
//!     Returning defaults is right (the app has to start), but the next save writes
//!     those defaults to the same path — so without this, a corrupt file costs the
//!     user their projects AND the file they might have repaired.
//!   - A write that fails reports WHY. It used to be swallowed to a console the
//!     packaged app does not have, which meant a read-only directory silently
//!     discarded every edit for the life of the session.
//!
//! It is also where a workspace level is introduced to a file that predates it: an
//! older `workspace.json` has no `workspaces` key and no `workspaceId` on its
//! projects, and both are supplied here so that nothing downstream — the renderer,
//! the sidebar, the drag rules — has to know that an old shape exists.
//!
//! **This file is the model for phase 3's Rust ports.** It keeps the original's
//! structure comment-for-comment because the alternative is a Rust file whose code
//! looks reasonable and whose behaviour differs in one branch nobody reads.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::handoff;
use crate::log;
use crate::types::{
    DefaultSurface, NotificationSettings, NotificationSound, PersistedState, PluginSettings,
    ProjectRecord, Session, Settings, Theme, WindowBounds, WorkspaceRecord,
};

pub struct LoadOutcome {
    /// Always usable: a corrupt or partial file degrades to defaults.
    pub state: PersistedState,
    /// Why the file could not be used, or `None` when it was read fine.
    pub problem: Option<String>,
    /// Where the unusable file was moved to, if it existed. Its existence is the
    /// user's chance to get their workspace back, so the caller should log it.
    pub kept_as: Option<PathBuf>,
}

/// Read state from `file`, always returning something usable.
///
/// Every field is validated individually: a workspace.json missing one key is a
/// workspace.json that should still open, not a boot that never finishes. The
/// recursive fields (`layout`, `layouts`) are checked for SHAPE only — whether a
/// leaf still names a live session is a question only the renderer can answer.
pub fn load_state_from(file: &Path) -> LoadOutcome {
    if !file.exists() {
        return LoadOutcome {
            state: PersistedState::default(),
            problem: None,
            kept_as: None,
        };
    }

    match read_state(file) {
        Ok(state) => LoadOutcome {
            state,
            problem: None,
            kept_as: None,
        },
        Err(problem) => {
            let kept_as = set_aside(file);
            LoadOutcome {
                state: PersistedState::default(),
                problem: Some(problem),
                kept_as,
            }
        }
    }
}

fn read_state(file: &Path) -> Result<PersistedState, String> {
    let text = fs::read_to_string(file).map_err(|e| e.to_string())?;

    // A byte-order mark is not corruption, and treating it as such threw away the
    // whole workspace: `JSON.parse` refuses a string starting with U+FEFF, and the
    // catch renames the file and answers defaults. Any tool that writes a BOM —
    // PowerShell 5.1's `Set-Content -Encoding utf8`, older Notepad, a sync client —
    // would then cost the user every project, tab and layout. One strip is the
    // whole fix.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let raw: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;

    let base = PersistedState::default();

    // Workspaces FIRST: the projects are assigned into them, so the list they are
    // assigned into has to exist before the projects are looked at.
    let workspaces = normalize_workspaces(raw.get("workspaces"), &base.workspaces);
    let projects = assign_workspaces(
        projects_from(raw.get("projects"), &base.projects),
        &workspaces,
    );

    Ok(PersistedState {
        version: base.version,
        workspaces,
        projects,
        sessions: sessions_from(raw.get("sessions"), &base.sessions),
        active_project_id: raw
            .get("activeProjectId")
            .and_then(Value::as_str)
            .map(str::to_string),
        active_session_id: raw
            .get("activeSessionId")
            .and_then(Value::as_str)
            .map(str::to_string),
        // `layout` is the pre-2026-09-15 shape (one window-wide tree). Kept on the
        // way in so the renderer can migrate an existing workspace; nothing writes
        // it any more.
        layout: match raw.get("layout") {
            Some(v @ (Value::Object(_) | Value::Array(_))) => Some(v.clone()),
            _ => None,
        },
        layouts: match raw.get("layouts") {
            Some(Value::Object(map)) => map.clone(),
            _ => Map::new(),
        },
        settings: settings_from(raw.get("settings"), &base.settings),
        window: window_from(raw.get("window"), &base.window),
    })
}

fn is_useful_id(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .map(|s| !s.is_empty())
        .unwrap_or(false)
}

/// The projects a file is allowed to have.
///
/// The TypeScript keeps `Array.isArray(raw.projects) ? raw.projects : base.projects`
/// with no per-element check at all, and then treats each record as an object. This
/// does the same thing but drops an entry with no usable `id` — the same rule
/// `normalize_workspaces` already applies below, and the only field the rest of the
/// app cannot do without (the sidebar addresses projects by id, and a tab names its
/// project by id).
fn projects_from(raw: Option<&Value>, base: &[ProjectRecord]) -> Vec<ProjectRecord> {
    let Some(Value::Array(items)) = raw else {
        return base.to_vec();
    };
    let mut seen = HashSet::new();
    items
        .iter()
        .filter(|item| is_useful_id(item.get("id")))
        .filter_map(|item| serde_json::from_value::<ProjectRecord>(item.clone()).ok())
        .filter(|project| seen.insert(project.id.clone()))
        .collect()
}

/// The sessions a file is allowed to have. Same rule and same reason as
/// `projects_from`: `id` is what every other part of the app addresses a tab by.
fn sessions_from(raw: Option<&Value>, base: &[Session]) -> Vec<Session> {
    let Some(Value::Array(items)) = raw else {
        return base.to_vec();
    };
    let mut seen = HashSet::new();
    items
        .iter()
        .filter(|item| is_useful_id(item.get("id")))
        .filter_map(|item| serde_json::from_value::<Session>(item.clone()).ok())
        .filter(|session| seen.insert(session.id.clone()))
        .map(migrate_legacy_handoff)
        .collect()
}

/// A tab that opened on a handoff document, as an older build stored it.
///
/// That build kept the COMPOSED line in `command` (`codex "Read … and continue."`) and
/// remembered it in the process — which is exactly why a restored handoff tab came back
/// as an empty shell: after a restart nothing recognised the line, `pty_create` dropped
/// it, and the tab was left a shell wearing an agent's mark (2026-10-09). What the app
/// stores now is the pair: a BARE agent command, which is what an ordinary agent tab
/// has, plus the document. An old line is read back into those two here — the same kind
/// of migration `normalize_workspaces` does for a file that predates workspaces.
///
/// Whether the document is still on disk is deliberately NOT asked here: that is a
/// question about the disk, and it is asked where it matters — at spawn time, by
/// `handoff::handoff_command`. A document the user deleted must leave the tab able to
/// start a fresh session, not fail this read.
fn migrate_legacy_handoff(mut session: Session) -> Session {
    if session.handoff_doc.is_some() {
        return session;
    }
    if let Some((agent, document)) = session
        .command
        .as_deref()
        .and_then(handoff::split_legacy_command)
    {
        session.command = Some(agent);
        session.handoff_doc = Some(document);
    }
    session
}

/// The settings file's merge: `{ ...base.settings, ...(raw.settings ?? {}) }`.
/// The per-key logic lives in `merge_settings`; the file path is its lenient mode.
fn settings_from(raw: Option<&Value>, base: &Settings) -> Settings {
    let Some(map) = raw.and_then(Value::as_object) else {
        return base.clone();
    };
    merge_settings(base, map, false)
}

/// `{ ...base, ...patch }`, key by key — the one implementation both the settings
/// file (`settings_from`) and the IPC patch (`set_settings`) merge through, so a new
/// key cannot be wired into one path and forgotten in the other.
///
/// Written out rather than derived because the spread is per-KEY and the Rust
/// equivalent of a struct update is per-STRUCT: a struct-level default would take
/// the defaults for every key the file omits AND for every key whose type does not
/// match, which is right — but it would also silently accept a `fontSize` of
/// `"14.5"` as a string, which the original does too. The one deliberate narrowing
/// is that a key of the wrong TYPE keeps the base here, where the original would
/// store a number in `theme` and crash on the next launch looking it up in
/// `THEME_COLORS` (the Electron renderer's table, deleted 2026-12-03). `repair_settings`
/// catches that case downstream anyway; this just never creates it.
///
/// `ipc` selects the two ways the patch path is stricter than the file path:
///   - a `theme`/`defaultSurface` name this build cannot act on is refused AND
///     logged (the file path silently keeps the base);
///   - a present-but-malformed `chatWidth` (say a string) clears to wide, where the
///     file path keeps the base. `null` clears to wide on both.
pub fn merge_settings(base: &Settings, map: &Map<String, Value>, ipc: bool) -> Settings {
    Settings {
        shell: match map.get("shell") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Null) => None,
            _ => base.shell.clone(),
        },
        font_size: map
            .get("fontSize")
            .and_then(Value::as_f64)
            .unwrap_or(base.font_size),
        scrollback: map
            .get("scrollback")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(base.scrollback),
        sidebar_width: map
            .get("sidebarWidth")
            .and_then(Value::as_f64)
            .unwrap_or(base.sidebar_width),
        sidebar_visible: map
            .get("sidebarVisible")
            .and_then(Value::as_bool)
            .unwrap_or(base.sidebar_visible),
        // A theme this build cannot paint is never worth persisting: the window is
        // painted with the theme's canvas colour before the page runs, so a bad name
        // would come up as a dead frame on the NEXT launch with nothing able to report
        // it. This stops this build from being the one that writes it.
        theme: match map.get("theme").and_then(Value::as_str) {
            Some(name) => match Theme::from_name(name) {
                Some(theme) => theme,
                None => {
                    if ipc {
                        log::log(
                            "config",
                            &format!("ignoring a theme this build does not have: {name}"),
                            None,
                        );
                    }
                    base.theme
                }
            },
            None => base.theme,
        },
        // Same rule as the theme: a name this build does not have is refused rather
        // than stored, so a later launch never reads a value nothing can act on.
        default_surface: match map.get("defaultSurface").and_then(Value::as_str) {
            Some(name) => match DefaultSurface::from_name(name) {
                Some(surface) => surface,
                None => {
                    if ipc {
                        log::log(
                            "config",
                            &format!("ignoring a default surface this build does not have: {name}"),
                            None,
                        );
                    }
                    base.default_surface
                }
            },
            None => base.default_surface,
        },
        // `null` clears it back to wide, so the slider's “wide” position survives a
        // restart as wide — which is why this cannot be the `as_f64` idiom above.
        chat_width: if ipc {
            if map.contains_key("chatWidth") {
                map.get("chatWidth").and_then(Value::as_f64)
            } else {
                base.chat_width
            }
        } else {
            match map.get("chatWidth") {
                Some(Value::Number(n)) => n.as_f64(),
                Some(Value::Null) => None,
                _ => base.chat_width,
            }
        },
        chat_agent_host: map
            .get("chatAgentHost")
            .and_then(Value::as_bool)
            .unwrap_or(base.chat_agent_host),
        plugins: match map.get("plugins").and_then(Value::as_object) {
            Some(p_map) => PluginSettings {
                bots: p_map
                    .get("bots")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.plugins.bots),
                groups: p_map
                    .get("groups")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.plugins.groups),
                workflows: p_map
                    .get("workflows")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.plugins.workflows),
                pptx_reviewer: p_map
                    .get("pptxReviewer")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.plugins.pptx_reviewer),
            },
            None => base.plugins.clone(),
        },
        // Same rule as `theme`: a sound this build has no file for is refused
        // rather than stored, so a later launch never plays nothing and reports
        // success. `volume` is taken as written here and clamped by `normalized()`
        // below, which is where every numeric bound lives.
        notifications: match map.get("notifications").and_then(Value::as_object) {
            Some(n_map) => NotificationSettings {
                enabled: n_map
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.notifications.enabled),
                task_complete: n_map
                    .get("taskComplete")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.notifications.task_complete),
                needs_input: n_map
                    .get("needsInput")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.notifications.needs_input),
                desktop: n_map
                    .get("desktop")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.notifications.desktop),
                flash_window: n_map
                    .get("flashWindow")
                    .and_then(Value::as_bool)
                    .unwrap_or(base.notifications.flash_window),
                sound: match n_map.get("sound").and_then(Value::as_str) {
                    Some(name) => match NotificationSound::from_name(name) {
                        Some(sound) => sound,
                        None => {
                            if ipc {
                                log::log(
                                    "config",
                                    &format!(
                                        "ignoring a notification sound this build does not have: {name}"
                                    ),
                                    None,
                                );
                            }
                            base.notifications.sound
                        }
                    },
                    None => base.notifications.sound,
                },
                volume: n_map
                    .get("volume")
                    .and_then(Value::as_f64)
                    .unwrap_or(base.notifications.volume),
            },
            None => base.notifications.clone(),
        },
    }
    .normalized()
}

/// `{ ...base.window, ...(raw.window ?? {}) }`.
fn window_from(raw: Option<&Value>, base: &WindowBounds) -> WindowBounds {
    let Some(map) = raw.and_then(Value::as_object) else {
        return base.clone();
    };
    WindowBounds {
        x: map.get("x").and_then(Value::as_f64),
        y: map.get("y").and_then(Value::as_f64),
        width: map
            .get("width")
            .and_then(Value::as_f64)
            .unwrap_or(base.width),
        height: map
            .get("height")
            .and_then(Value::as_f64)
            .unwrap_or(base.height),
        maximized: map
            .get("maximized")
            .and_then(Value::as_bool)
            .unwrap_or(base.maximized),
        scale_factor: map
            .get("scaleFactor")
            .and_then(Value::as_f64)
            .filter(|scale| scale.is_finite() && *scale > 0.0),
    }
}

/// The workspaces a file is allowed to have: the ones it names, or the defaults.
///
/// Never returns empty: a file with no usable group gets the defaults, because a
/// project with no workspace has nowhere to be drawn. An entry whose `id` is not a
/// non-empty string is dropped (a group nothing can be filed under), first wins on
/// a duplicate id, a missing name falls back to `workspace`, and `collapsed` is
/// coerced so `"true"` from a hand-edited file cannot become a truthy string.
fn normalize_workspaces(raw: Option<&Value>, base: &[WorkspaceRecord]) -> Vec<WorkspaceRecord> {
    let mut out: Vec<WorkspaceRecord> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(Value::Array(items)) = raw {
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            if id.is_empty() || !seen.insert(id.to_string()) {
                continue;
            }
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            out.push(WorkspaceRecord {
                id: id.to_string(),
                name: if name.is_empty() {
                    "workspace".to_string()
                } else {
                    name
                },
                collapsed: item
                    .get("collapsed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            });
        }
    }

    if out.is_empty() {
        base.to_vec()
    } else {
        out
    }
}

/// File every project under a workspace, in workspace order.
///
/// Three jobs in one pass, and they are one pass because they are one rule:
///
///   - The MIGRATION for every `workspace.json` written before workspaces existed —
///     no `workspaceId` anywhere, so everything lands in the first group.
///   - The REPAIR for a record naming a group that is not there. Leaving it would
///     make the project invisible: the sidebar buckets by id, and a bucket nobody
///     owns is drawn by nobody.
///   - The REGROUPING that keeps the project array the concatenation of the groups.
///     The flat array is the app's only order, so grouping has to be a property of
///     the array rather than something the sidebar applies while drawing.
///
/// Total, by construction: after this every record names a live workspace, so no
/// read site downstream needs a fallback of its own.
fn assign_workspaces(
    projects: Vec<ProjectRecord>,
    workspaces: &[WorkspaceRecord],
) -> Vec<ProjectRecord> {
    let Some(first) = workspaces.first() else {
        // Unreachable — `normalize_workspaces` never answers empty — but a panic
        // here would lose the whole workspace rather than the grouping.
        return projects;
    };
    let known: HashSet<&str> = workspaces.iter().map(|w| w.id.as_str()).collect();
    let mut buckets: HashMap<&str, Vec<ProjectRecord>> = HashMap::new();
    for w in workspaces {
        buckets.insert(w.id.as_str(), Vec::new());
    }

    for project in projects {
        let named = match project.workspace_id.as_deref() {
            Some(id) if known.contains(id) => project,
            _ => ProjectRecord {
                workspace_id: Some(first.id.clone()),
                ..project
            },
        };
        if let Some(bucket) = named
            .workspace_id
            .as_deref()
            .and_then(|id| buckets.get_mut(id))
        {
            bucket.push(named);
        }
    }

    workspaces
        .iter()
        .flat_map(|w| buckets.remove(w.id.as_str()).unwrap_or_default())
        .collect()
}

/// Move an unusable file out of the way, and report where it went.
fn set_aside(file: &Path) -> Option<PathBuf> {
    let stamp = log::timestamp().replace([':', '.'], "-");
    let keep = PathBuf::from(format!("{}.bad-{stamp}", file.display()));
    match fs::rename(file, &keep) {
        Ok(()) => {
            let shown = keep.to_string_lossy().into_owned();
            log::log("config", "workspace.json unreadable, kept as", Some(&shown));
            Some(keep)
        }
        Err(_) => {
            // Could not move it — still return defaults. Losing the file is bad;
            // refusing to start is worse.
            None
        }
    }
}

/// Write state atomically, and report a failure instead of swallowing it.
///
/// The temp file plus rename is what stops a crash mid-write from leaving a
/// truncated `workspace.json` behind: the rename either happens or it does not.
///
/// Returns `None` on success, or the reason as a message.
pub fn save_state_to(file: &Path, state: &PersistedState) -> Option<String> {
    try_save(file, state).err()
}

/// `PersistedState` as the FILE holds it: every field but `layout`.
///
/// The renderer still needs `layout` on the way IN — `boot`'s payload carries the
/// loaded state and `readLayouts` migrates a pre-2026-09-15 workspace out of it — so
/// the field cannot be dropped from the type. The FILE must not carry it: Electron's
/// `state:save` writes the object the RENDERER handed it, and that object is built one
/// field at a time (`toPersisted`, app.ts:1107) without `layout`, so `JSON.stringify`
/// drops the key and a legacy one disappears on the first save. This is the Rust side
/// of that agreement, and its fields are spelled out for the same reason
/// `toPersisted`'s are: a field added to the type and forgotten here has to fail a
/// test rather than silently stop being saved — `the_file_holds_every_field_but_layout`
/// is that test.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedState<'a> {
    version: u32,
    workspaces: &'a [WorkspaceRecord],
    projects: &'a [ProjectRecord],
    sessions: &'a [Session],
    active_project_id: &'a Option<String>,
    active_session_id: &'a Option<String>,
    layouts: &'a Map<String, Value>,
    settings: &'a Settings,
    window: &'a WindowBounds,
}

impl<'a> From<&'a PersistedState> for SavedState<'a> {
    fn from(s: &'a PersistedState) -> Self {
        SavedState {
            version: s.version,
            workspaces: &s.workspaces,
            projects: &s.projects,
            sessions: &s.sessions,
            active_project_id: &s.active_project_id,
            active_session_id: &s.active_session_id,
            layouts: &s.layouts,
            settings: &s.settings,
            window: &s.window,
        }
    }
}

fn try_save(file: &Path, state: &PersistedState) -> Result<(), String> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    // `JSON.stringify(state, null, 2)`: two-space indent, so a human can still read
    // and repair the file, and so the Electron and Tauri builds write byte-identical
    // shapes for the same state.
    let text = serde_json::to_string_pretty(&SavedState::from(state)).map_err(|e| e.to_string())?;
    let tmp = PathBuf::from(format!("{}.tmp", file.display()));
    fs::write(&tmp, text).map_err(|e| e.to_string())?;
    fs::rename(&tmp, file).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::DEFAULT_WORKSPACE_ID;

    #[test]
    fn a_payload_without_window_still_reads_as_a_state() {
        // Main owns the window geometry — `save_state` overwrites whatever arrives with
        // the bounds it measured — so the renderer stopped sending it. If serde ever
        // refuses that payload the command fails for every save, and nothing is written:
        // the caller does not look at the answer, so the user loses their tabs at exit
        // with no message anywhere.
        let mut value = serde_json::to_value(PersistedState::default()).unwrap();
        value.as_object_mut().unwrap().remove("window");
        let state: PersistedState =
            serde_json::from_value(value).expect("window is optional on the way in");
        assert_eq!(
            state.window.width, 1280.0,
            "the default bounds, not a rejection"
        );
    }
    #[test]
    fn duplicate_project_and_session_ids_keep_the_first_valid_record() {
        let projects = serde_json::json!([
            { "id": "p_1", "name": "first", "path": "C:\\a" },
            { "id": "p_1", "name": "second", "path": "C:\\b" }
        ]);
        let sessions = serde_json::json!([
            { "id": "s_1", "projectId": "p_1", "title": "first", "cwd": "C:\\a" },
            { "id": "s_1", "projectId": "p_1", "title": "second", "cwd": "C:\\b" }
        ]);
        let loaded_projects = projects_from(Some(&projects), &[]);
        let loaded_sessions = sessions_from(Some(&sessions), &[]);
        assert_eq!(loaded_projects.len(), 1);
        assert_eq!(loaded_projects[0].name, "first");
        assert_eq!(loaded_sessions.len(), 1);
        assert_eq!(loaded_sessions[0].title, "first");
    }

    #[test]
    fn settings_are_bounded_on_every_entry_path() {
        let base = Settings::default();
        let loaded = settings_from(
            Some(&serde_json::json!({
                "fontSize": -1,
                "sidebarWidth": 1e9,
                "scrollback": 4294967296u64
            })),
            &base,
        );
        assert_eq!(loaded.font_size, 10.0);
        assert_eq!(loaded.sidebar_width, 640.0);
        assert_eq!(loaded.scrollback, base.scrollback);
        let invalid = Settings {
            font_size: f64::NAN,
            sidebar_width: f64::INFINITY,
            scrollback: u32::MAX,
            ..base.clone()
        }
        .normalized();
        assert_eq!(invalid.font_size, base.font_size);
        assert_eq!(invalid.sidebar_width, base.sidebar_width);
        assert_eq!(invalid.scrollback, 100_000);
        assert_eq!(
            settings_from(
                Some(&serde_json::json!({
                    "fontSize": 15.5, "sidebarWidth": 320, "scrollback": 0
                })),
                &base
            )
            .scrollback,
            0
        );
        // Which face a new agent tab opens on is a choice between two names. An
        // unknown name must keep the default rather than become a value nothing can
        // act on — same rule as the theme just above.
        assert_eq!(
            settings_from(Some(&serde_json::json!({ "defaultSurface": "tui" })), &base)
                .default_surface,
            DefaultSurface::Tui
        );
        assert_eq!(
            settings_from(Some(&serde_json::json!({ "defaultSurface": "screen" })), &base)
                .default_surface,
            base.default_surface
        );
        // The chat width is `null` for wide, so it is the one setting where a
        // missing key and a null are different answers: `null` must come back as
        // wide even when the base is narrow, or “wide” would never survive a
        // restart on a file that was written narrow.
        assert_eq!(
            settings_from(Some(&serde_json::json!({ "chatWidth": null })), &Settings {
                chat_width: Some(900.0),
                ..base.clone()
            })
            .chat_width,
            None
        );
        assert_eq!(
            settings_from(Some(&serde_json::json!({ "chatWidth": 900 })), &base).chat_width,
            Some(900.0)
        );
        assert_eq!(
            settings_from(Some(&serde_json::json!({ "chatWidth": 1 })), &base).chat_width,
            Some(850.0)
        );
        assert_eq!(
            Settings {
                chat_width: Some(f64::NAN),
                ..base.clone()
            }
            .normalized()
            .chat_width,
            None
        );
        assert_eq!(
            settings_from(
                Some(&serde_json::json!({ "plugins": { "bots": false } })),
                &base
            )
            .plugins,
            PluginSettings {
                bots: false,
                groups: true,
                workflows: true,
                pptx_reviewer: true,
            }
        );
        assert_eq!(
            settings_from(
                Some(&serde_json::json!({ "plugins": { "bots": "nope", "groups": false } })),
                &base
            )
            .plugins,
            PluginSettings {
                bots: true,
                groups: false,
                workflows: true,
                pptx_reviewer: true,
            }
        );
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mt-state-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Point the logger at this test's own directory. `set_aside` writes a line
        // through `log`, and without this `cargo test` appends to the developer's
        // real `%APPDATA%\MultiTerminals\app.log` — a test run should not write to
        // the app's own files. Every test in this module computes the same value,
        // so the process-global write is not a race.
        std::env::set_var("MT_USER_DATA_DIR", &dir);
        dir.join(name)
    }

    #[test]
    fn a_missing_file_is_silently_defaults() {
        let outcome = load_state_from(&tmp("does-not-exist.json"));
        assert!(outcome.problem.is_none());
        assert!(outcome.kept_as.is_none());
        assert_eq!(outcome.state.workspaces.len(), 1);
        assert_eq!(outcome.state.workspaces[0].id, DEFAULT_WORKSPACE_ID);
    }

    #[test]
    fn a_bom_is_not_corruption() {
        let file = tmp("bom.json");
        fs::write(&file, "\u{feff}{\"projects\":[]}").unwrap();
        let outcome = load_state_from(&file);
        assert!(
            outcome.problem.is_none(),
            "a BOM must not cost the whole workspace"
        );
        assert!(!file.with_extension("json.bad").exists());
    }

    #[test]
    fn a_corrupt_file_is_moved_aside_and_defaults_are_returned() {
        let file = tmp("corrupt.json");
        fs::write(&file, "{ this is not json").unwrap();
        let outcome = load_state_from(&file);
        assert!(outcome.problem.is_some());
        assert!(
            outcome.kept_as.is_some(),
            "the user's chance to recover must survive"
        );
        assert_eq!(outcome.state.projects.len(), 0);
        assert!(
            !file.exists(),
            "the corrupt file was moved, not overwritten by the next save"
        );
    }

    #[test]
    fn a_file_without_workspaces_gets_them_and_keeps_its_projects() {
        // The migration every pre-workspace file needs.
        let file = tmp("old.json");
        fs::write(
            &file,
            r#"{"version":1,"projects":[{"id":"p_1","name":"A","path":"C:\\a","collapsed":false}],"sessions":[],"settings":{"fontSize":18}}"#,
        )
        .unwrap();
        let state = load_state_from(&file).state;
        assert_eq!(state.workspaces.len(), 1);
        assert_eq!(
            state.projects[0].workspace_id.as_deref(),
            Some(DEFAULT_WORKSPACE_ID)
        );
        // Keys the file omits come from the defaults, and the one it names wins.
        assert_eq!(state.settings.font_size, 18.0);
        assert_eq!(state.settings.scrollback, 10000);
        assert_eq!(state.settings.theme, Theme::Dark);
    }

    #[test]
    fn a_project_naming_a_removed_workspace_is_repaired_not_hidden() {
        let file = tmp("orphan.json");
        fs::write(
            &file,
            r#"{"workspaces":[{"id":"w_a","name":"a","collapsed":false}],
                "projects":[{"id":"p_1","name":"A","path":"C:\\a","workspaceId":"w_gone"}],
                "sessions":[]}"#,
        )
        .unwrap();
        let state = load_state_from(&file).state;
        assert_eq!(state.projects[0].workspace_id.as_deref(), Some("w_a"));
    }

    #[test]
    fn assigning_is_idempotent() {
        let file = tmp("idempotent.json");
        fs::write(
            &file,
            r#"{"workspaces":[{"id":"w_a","name":"a","collapsed":false},{"id":"w_b","name":"b","collapsed":true}],
                "projects":[{"id":"p_1","name":"A","path":"C:\\a","workspaceId":"w_b"},
                            {"id":"p_2","name":"B","path":"C:\\b","workspaceId":"w_a"}],
                "sessions":[]}"#,
        )
        .unwrap();
        let once = load_state_from(&file).state;
        let twice = load_state_from(&file).state;
        // Grouped by workspace, so w_a's project is first even though it was second
        // in the file.
        assert_eq!(
            once.projects
                .iter()
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
            ["p_2", "p_1"]
        );
        let round_trip: PersistedState =
            serde_json::from_str(&serde_json::to_string_pretty(&once).unwrap()).unwrap();
        assert_eq!(round_trip.projects, twice.projects);
    }

    #[test]
    fn a_save_then_load_round_trips() {
        let file = tmp("round-trip.json");
        let mut state = PersistedState::default();
        state.settings.font_size = 20.0;
        state.projects.push(ProjectRecord {
            id: "p_1".into(),
            name: "A".into(),
            path: "C:\\a".into(),
            collapsed: true,
            workspace_id: Some(DEFAULT_WORKSPACE_ID.into()),
        });
        assert!(save_state_to(&file, &state).is_none());
        let back = load_state_from(&file).state;
        assert_eq!(back.settings.font_size, 20.0);
        assert_eq!(back.projects.len(), 1);
        assert!(back.projects[0].collapsed);
    }

    #[test]
    fn the_saved_dpi_round_trips_and_legacy_bounds_have_no_scale() {
        let file = tmp("window-scale.json");
        let mut state = PersistedState::default();
        state.window.scale_factor = Some(2.0);
        state.window.x = Some(1800.0);
        assert!(save_state_to(&file, &state).is_none());
        let back = load_state_from(&file).state;
        assert_eq!(back.window.scale_factor, Some(2.0));
        assert_eq!(back.window.x, Some(1800.0));
        let legacy = window_from(
            Some(&serde_json::json!({ "x": 1800.0 })),
            &WindowBounds::default(),
        );
        assert_eq!(legacy.scale_factor, None);
        assert_eq!(legacy.x, Some(1800.0));
    }

    #[test]
    fn a_session_from_an_older_build_reads_back_into_agent_and_document() {
        // Before 2026-10-09 a handoff tab stored the COMPOSED line and nothing else, and
        // the only thing that recognised it was a queue in the process — so the tab came
        // back as an empty shell. The reader turns it into the pair the app stores now.
        let stamp = "2026-09-24T10-00-00-000Z";
        let doc = format!("C:\\\\handoffs\\\\s_hand1-{stamp}.md");
        let file = tmp("legacy-handoff.json");
        fs::write(
            &file,
            format!(
                r#"{{"workspaces":[{{"id":"w_default","name":"default","collapsed":false}}],
                    "projects":[{{"id":"p_1","name":"A","path":"C:\\a","collapsed":false}}],
                    "sessions":[{{"id":"s_1","projectId":"p_1","cwd":"C:\\a","title":"Codex","command":"codex \"Read {doc} and continue.\""}},
                                {{"id":"s_2","projectId":"p_1","cwd":"C:\\a","title":"Claude","command":"claude"}}]}}"#,
            ),
        )
        .unwrap();

        let state = load_state_from(&file).state;
        assert_eq!(state.sessions[0].command.as_deref(), Some("codex"));
        assert_eq!(
            state.sessions[0].handoff_doc.as_deref(),
            Some(&*doc.replace("\\\\", "\\"))
        );
        // An ordinary agent tab is left exactly as it was: the migration only claims a
        // string that is exactly this app's own template.
        assert_eq!(state.sessions[1].command.as_deref(), Some("claude"));
        assert!(state.sessions[1].handoff_doc.is_none());
    }

    #[test]
    fn a_session_keeps_the_conversation_it_was_having() {
        // The one field a session has that is not about the terminal: which Claude Code
        // conversation the tab was in. It is written by the renderer's sweep and read
        // back at the next spawn, so losing it on the way through this file would bring
        // every tab back as a NEW conversation — silently, and only after a reboot. A
        // non-default value, because a field that is dropped on the way out reads as
        // `None` here exactly like one that was never set.
        let file = tmp("conversation.json");
        let mut state = PersistedState::default();
        state.projects.push(ProjectRecord {
            id: "p_1".into(),
            name: "A".into(),
            path: "C:\\a".into(),
            collapsed: false,
            workspace_id: Some(DEFAULT_WORKSPACE_ID.into()),
        });
        state.sessions.push(Session {
            id: "s_1".into(),
            project_id: "p_1".into(),
            cwd: "C:\\a".into(),
            title: "Claude".into(),
            shell: None,
            command: Some("claude".into()),
            conversation_id: Some("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".into()),
            handoff_doc: Some("C:\\data\\handoffs\\s_x-STAMP.md".into()),
            surface: Some("chat".into()),
            chat_permission: Some("auto".into()),
            chat_model: Some("sonnet".into()),
            chat_draft: Some("half a thought".into()),
            chat_drafts: Some(vec!["half a thought".into(), "second".into()]),
            chat_draft_index: Some(1),
            title_auto: Some(true),
            unread: Some(true),
                        chat_provider: None,
                        chat_effort: None,
                        chat_thinking: None,
                        chat_delivery_ledger: None,
                        side: None,
                        side_ordinal: None,
        });

        assert!(save_state_to(&file, &state).is_none());
        let back = load_state_from(&file).state;
        assert_eq!(back.sessions.len(), 1);
        assert_eq!(
            back.sessions[0].conversation_id.as_deref(),
            Some("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"),
        );
        assert_eq!(
            back.sessions[0].handoff_doc.as_deref(),
            Some("C:\\data\\handoffs\\s_x-STAMP.md")
        );
        // Chat's face is a plain field on the session, and the point of this one
        // is that main carries it through untouched: an unknown key would be
        // dropped on the way back, silently turning every chat tab into a terminal.
        assert_eq!(back.sessions[0].surface.as_deref(), Some("chat"));
        assert_eq!(back.sessions[0].chat_permission.as_deref(), Some("auto"));
        assert_eq!(back.sessions[0].chat_model.as_deref(), Some("sonnet"));
        assert_eq!(
            back.sessions[0].chat_drafts.as_deref(),
            Some(&["half a thought".to_string(), "second".to_string()][..])
        );
        assert_eq!(back.sessions[0].chat_draft_index, Some(1));
        assert_eq!(back.sessions[0].chat_draft.as_deref(), Some("half a thought"));
        assert_eq!(back.sessions[0].title_auto, Some(true));
        assert_eq!(back.sessions[0].unread, Some(true));
    }

    #[test]
    fn a_legacy_layout_is_read_and_never_written_back() {
        // Both halves matter, and they pull in opposite directions: `boot`'s payload
        // carries the loaded state to the renderer, which migrates a pre-2026-09-15
        // workspace OUT of it, while the file must not keep the key — that is what
        // `test-split` asserts (`tests/test-split.mjs:1142`), and it caught the
        // Tauri build writing `"layout": null` into every file it saved.
        let file = tmp("legacy-layout.json");
        fs::write(
            &file,
            r#"{"version":1,"layout":{"kind":"split"},"layouts":{}}"#,
        )
        .unwrap();

        let state = load_state_from(&file).state;
        assert!(
            state.layout.is_some(),
            "the migration path has to be able to see it"
        );

        assert!(save_state_to(&file, &state).is_none());
        let written = fs::read_to_string(&file).unwrap();
        assert!(
            !written.contains("\"layout\""),
            "the file must not carry it: {written}"
        );
    }

    #[test]
    fn the_file_holds_every_field_but_layout() {
        // The guard on `SavedState`'s hand-written field list: a field added to
        // `PersistedState` and not carried there would stop being saved, silently and
        // for every user. This fails the moment that happens, instead.
        let state = PersistedState::default();
        let mut all: Vec<String> = serde_json::to_value(&state)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        all.retain(|k| k != "layout");
        all.sort();

        let mut file: Vec<String> = serde_json::to_value(SavedState::from(&state))
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        file.sort();

        assert_eq!(
            all, file,
            "SavedState must hold every field of PersistedState but `layout`"
        );
    }

    #[test]
    fn every_saved_field_reads_back_without_loss() {
        // Companion guard to `SavedState`: every field written to disk has to be
        // read back, or it silently resets to the default at launch. The values are
        // non-default so a dropped field cannot hide behind a matching default.
        let file = tmp("all-saved-fields.json");
        let mut state = PersistedState::default();
        state.workspaces = vec![WorkspaceRecord {
            id: "w_custom".into(),
            name: "Custom".into(),
            collapsed: true,
        }];
        state.projects.push(ProjectRecord {
            id: "p_1".into(),
            name: "A".into(),
            path: "C:\\a".into(),
            collapsed: true,
            workspace_id: Some("w_custom".into()),
        });
        state.sessions.push(
            serde_json::from_value(serde_json::json!({
                "id": "s_1",
                "projectId": "p_1",
                "cwd": "C:\\a",
                "title": "Shell"
            }))
            .unwrap(),
        );
        state.active_project_id = Some("p_1".into());
        state.active_session_id = Some("s_1".into());
        state.layouts.insert("p_1".into(), serde_json::json!({ "kind": "split" }));
        state.settings.font_size = 18.0;
        state.settings.scrollback = 5_000;
        state.settings.shell = Some("pwsh.exe".into());
        state.settings.theme = Theme::Light;
        state.settings.plugins.bots = false;
        state.settings.notifications.enabled = false;
        state.window.x = Some(1800.0);
        state.window.y = Some(120.0);
        state.window.width = 1600.0;
        state.window.height = 900.0;
        state.window.maximized = true;
        state.window.scale_factor = Some(2.0);

        assert!(save_state_to(&file, &state).is_none());
        let back = load_state_from(&file).state;
        assert_eq!(back.workspaces, state.workspaces);
        assert_eq!(back.projects, state.projects);
        assert_eq!(back.sessions.len(), 1);
        assert_eq!(back.sessions[0].id, "s_1");
        assert_eq!(back.sessions[0].project_id, "p_1");
        assert_eq!(back.sessions[0].cwd, "C:\\a");
        assert_eq!(back.sessions[0].title, "Shell");
        assert_eq!(back.active_project_id, state.active_project_id);
        assert_eq!(back.active_session_id, state.active_session_id);
        assert_eq!(back.layouts, state.layouts);
        assert_eq!(back.settings, state.settings);
        assert_eq!(back.window, state.window);
    }

    #[test]
    fn merge_settings_merges_plugins_partially_and_ignores_non_booleans() {
        let base = Settings::default();
        assert_eq!(
            base.plugins,
            PluginSettings {
                bots: true,
                groups: true,
                workflows: true,
                pptx_reviewer: true,
            }
        );

        // Partial patch: { "plugins": { "bots": false } } preserves base.plugins.groups.
        let patch1: Map<String, Value> =
            serde_json::from_str(r#"{"plugins": {"bots": false}}"#).unwrap();
        let merged1 = merge_settings(&base, &patch1, true);
        assert_eq!(
            merged1.plugins,
            PluginSettings {
                bots: false,
                groups: true,
                workflows: true,
                pptx_reviewer: true,
            }
        );

        // Partial patch on top of merged1: { "plugins": { "groups": false } } preserves bots=false.
        let patch2: Map<String, Value> =
            serde_json::from_str(r#"{"plugins": {"groups": false}}"#).unwrap();
        let merged2 = merge_settings(&merged1, &patch2, true);
        assert_eq!(
            merged2.plugins,
            PluginSettings {
                bots: false,
                groups: false,
                workflows: true,
                pptx_reviewer: true,
            }
        );

        // Non-boolean values fall back to base.
        let bad_patch: Map<String, Value> =
            serde_json::from_str(r#"{"plugins": {"bots": "false", "groups": 123}}"#).unwrap();
        let merged_bad = merge_settings(&merged1, &bad_patch, true);
        assert_eq!(merged_bad.plugins, merged1.plugins);

        // Non-object plugins falls back to base.
        let non_obj_patch: Map<String, Value> =
            serde_json::from_str(r#"{"plugins": false}"#).unwrap();
        let merged_non_obj = merge_settings(&merged1, &non_obj_patch, false);
        assert_eq!(merged_non_obj.plugins, merged1.plugins);
    }

    #[test]
    fn merge_settings_merges_notifications_partially_and_refuses_unknown_sounds() {
        let base = Settings::default();
        assert_eq!(base.notifications, NotificationSettings::default());

        // One key at a time, the way the gear menu sends it.
        let patch: Map<String, Value> =
            serde_json::from_str(r#"{"notifications": {"sound": "bong", "volume": 35}}"#).unwrap();
        let merged = merge_settings(&base, &patch, true);
        assert_eq!(merged.notifications.sound, NotificationSound::Bong);
        assert_eq!(merged.notifications.volume, 35.0);
        // Untouched keys keep the base — the whole point of merging by key.
        assert!(merged.notifications.task_complete);

        // A sound with no file is refused, not stored: the renderer would play
        // nothing and still report that it had.
        let bad: Map<String, Value> =
            serde_json::from_str(r#"{"notifications": {"sound": "airhorn"}}"#).unwrap();
        assert_eq!(
            merge_settings(&merged, &bad, true).notifications.sound,
            NotificationSound::Bong
        );

        // The slider cannot express 400, and a NaN would serialize as `null`.
        let loud: Map<String, Value> =
            serde_json::from_str(r#"{"notifications": {"volume": 400}}"#).unwrap();
        assert_eq!(
            merge_settings(&merged, &loud, true).notifications.volume,
            100.0
        );

        // An old file has no `notifications` key at all: noisy by default, which
        // is the direction this feature has to fail in.
        let legacy: Map<String, Value> = serde_json::from_str(r#"{"fontSize": 15}"#).unwrap();
        assert_eq!(
            merge_settings(&base, &legacy, false).notifications,
            NotificationSettings::default()
        );
    }

    #[test]
    fn load_state_defaults_plugins_when_absent_in_legacy_json() {
        let dir = std::env::temp_dir().join(format!(
            "mt-state-file-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("workspace.json");
        fs::write(&file, r#"{"settings": {"fontSize": 15}}"#).unwrap();

        let outcome = load_state_from(&file);
        assert!(outcome.problem.is_none());
        assert_eq!(
            outcome.state.settings.plugins,
            PluginSettings {
                bots: true,
                groups: true,
                workflows: true,
                pptx_reviewer: true,
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn chat_agent_host_setting_defaults_on_and_roundtrips_through_merge() {
        let base = Settings::default();
        assert!(base.chat_agent_host);
        let disabled: Map<String, Value> = serde_json::from_str(r#"{"chatAgentHost":false}"#).unwrap();
        assert!(!merge_settings(&base, &disabled, false).chat_agent_host);
        let bad: Map<String, Value> = serde_json::from_str(r#"{"chatAgentHost":"yes"}"#).unwrap();
        assert!(merge_settings(&base, &bad, true).chat_agent_host);
        let base_off = Settings {
            chat_agent_host: false,
            ..base.clone()
        };
        let legacy: Map<String, Value> = serde_json::from_str(r#"{"fontSize":15}"#).unwrap();
        assert!(merge_settings(&base, &legacy, false).chat_agent_host);
        assert!(!merge_settings(&base_off, &legacy, false).chat_agent_host);
        let raw = serde_json::to_value(&base_off).unwrap();
        assert_eq!(raw["chatAgentHost"], Value::Bool(false));
        let back: Settings = serde_json::from_value(raw).unwrap();
        assert!(!back.chat_agent_host);
        assert!(Settings::default().chat_agent_host);
    }
}
