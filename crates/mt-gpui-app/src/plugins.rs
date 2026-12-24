//! Plugin service wiring for the GPUI shell.
//! Plugin service wiring for the GPUI shell.
//!
//! The shell embeds the real Bots, Groups and Workflows views from
//! `mt-gpui-bots` / `mt-gpui-groups` / `mt-gpui-workflows`. Normal launches
//! initialize the process-global plugins once, exactly like the Tauri shell
//! (`src/main.rs`). Smoke and headless launches never touch the real
//! user data dir or start schedulers/sessions: they build views over an
//! isolated temp-dir fixture with a silent automation runner instead.
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use mt_core::host_spi::StepSessionHost;
use mt_core::types::PluginSettings;
use mt_gpui_bots::backend::SilentAutomationRunner;
use mt_gpui_groups::GroupsBackend;
use mt_gpui_workflows::{EngineBackend, NoopStepHost, WorkflowsBackend};
use mt_plugin_bots::BotsService;
use mt_plugin_groups::GroupsService;
/// Where the plugin services come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginMode {
    /// Real user data dir + process-global plugin services + scheduler.
    Live,
    /// Isolated temp fixture; real user data is never touched.
    Fixture,
}

/// True when the process was started with `MT_HEADLESS=1`.
pub fn headless_requested() -> bool {
    std::env::var("MT_HEADLESS").as_deref() == Ok("1")
}

/// Dev-only E2E hook: run real plugin views over the isolated fixture store
/// (screenshots need seeded Bots/Workflows content without touching live data).
/// Production launches leave this unset and stay on [`PluginMode::Live`].
pub fn e2e_fixture_requested() -> bool {
    std::env::var("MT_GPUI_E2E_FIXTURE")
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false)
}

/// E2E fixture for the Bots "Working on" dedupe screenshot: injects two live
/// workers linked to two working items via `botItemId`.
pub fn e2e_fixture_working_on_requested() -> bool {
    e2e_fixture_requested()
        && std::env::var("MT_GPUI_E2E_FIXTURE_WORKING_ON")
            .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
            .unwrap_or(false)
}

/// Extra E2E fixture content (seeded Groups conversation + Workflows run).
/// Defaults off so smoke/headless tests keep the minimal fixture contract.
pub fn e2e_fixture_content_requested() -> bool {
    std::env::var("MT_GPUI_E2E_FIXTURE_CONTENT")
        .map(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false)
}

/// Smoke and headless runs must not touch the real user data dir or start the
/// automation scheduler; every other launch uses the real services unless the
/// E2E fixture hook explicitly requested the isolated plugin store.
pub fn plugin_mode(smoke: bool, headless: bool) -> PluginMode {
    if smoke || headless || e2e_fixture_requested() {
        PluginMode::Fixture
    } else {
        PluginMode::Live
    }
}

/// Backends handed to the Bots, Groups and Workflows GPUI views. Each side
/// carries its own actionable error so a failed/disabled plugin still renders
/// an error card.
pub struct PluginBackends {
    pub bots: Result<Arc<BotsService>, String>,
    pub groups: Result<GroupsBackend, String>,
    pub workflows: Result<Arc<dyn WorkflowsBackend>, String>,
    /// Temp fixture directory owned by the shell in [`PluginMode::Fixture`].
    pub fixture_dir: Option<PathBuf>,
    /// Temp fixture directory for the Workflows backend in fixture mode.
    pub workflows_fixture_dir: Option<PathBuf>,
}

/// Build the plugin backends for this launch.
pub fn build_plugin_backends(
    mode: PluginMode,
    data_dir: &Path,
    plugins: &PluginSettings,
) -> PluginBackends {
    match mode {
        PluginMode::Live => live_backends(data_dir, plugins),
        PluginMode::Fixture => fixture_backends(),
    }
}

/// Isolated temp-dir Bots + Groups backends for smoke/headless runs. Uses
/// `BotsService::new_for_test` (no scheduler) and a silent automation runner.
/// Isolated temp-dir Bots + Groups + Workflows backends for smoke/headless
/// runs. Uses `BotsService::new_for_test` (no scheduler), a silent automation
/// runner and `NoopStepHost` (no agent processes are launched).
pub fn fixture_backends() -> PluginBackends {
    match fixture_backends_inner() {
        Ok((dir, bots, groups, workflows_dir, workflows)) => PluginBackends {
            bots: Ok(bots),
            groups: Ok(groups),
            workflows: Ok(workflows),
            fixture_dir: Some(dir),
            workflows_fixture_dir: Some(workflows_dir),
        },
        Err(error) => {
            let message = format!("Plugin fixture could not be prepared: {error}");
            PluginBackends {
                bots: Err(message.clone()),
                groups: Err(message.clone()),
                workflows: Err(message),
                fixture_dir: None,
                workflows_fixture_dir: None,
            }
        }
    }
}

type FixtureBackendsTuple = (
    PathBuf,
    Arc<BotsService>,
    GroupsBackend,
    PathBuf,
    Arc<dyn WorkflowsBackend>,
);

#[cfg(any(test, feature = "test-fixtures"))]
fn fixture_backends_inner() -> Result<FixtureBackendsTuple, String> {
    let dir = mt_gpui_bots::headless::temp_fixture_dir("shell")?;
    mt_gpui_bots::headless::write_fixture(&dir)?;
    let service = BotsService::new_for_test(
        dir.clone(),
        Arc::new(SilentAutomationRunner),
    );
    let bots = Arc::clone(&service);
    let content = e2e_fixture_content_requested();
    if content {
        seed_fixture_groups(&dir)?;
    }
    let groups = GroupsBackend::with_bots_service(&dir, service);
    let (workflows_dir, workflows) = if content {
        fixture_workflows_content()?
    } else {
        fixture_workflows_backend()?
    };
    Ok((dir, bots, groups, workflows_dir, workflows))
}

#[cfg(any(test, feature = "test-fixtures"))]
/// Seed one realistic Group + conversation through the real store, without
/// dispatching bot turns (the Dispatch view backend reads the same files).
fn seed_fixture_groups(dir: &Path) -> Result<(), String> {
    use mt_plugin_groups::groups::{
        BotGroupMessage, BotGroupMessageAuthor, BotGroupReplyMode, CreateBotGroupInput,
        GroupManager,
    };
    let mut manager = GroupManager::open(dir);
    let group = manager
        .create_group(CreateBotGroupInput {
            name: "Release Room".to_string(),
            reply_mode: BotGroupReplyMode::All,
            default_bot_id: Some("bot_alpha".to_string()),
            member_bot_ids: vec!["bot_alpha".to_string(), "bot_beta".to_string()],
            allow_peer_mentions: Some(true),
            group_md: Some(
                "# Release Room\n\nShared release readiness notes for the GPUI 1.0.0 cutover.\n"
                    .to_string(),
            ),
        })
        .map_err(|error| format!("seed group: {error}"))?;
    let home = PathBuf::from(&group.home_path);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(1);
    let entries: [(BotGroupMessageAuthor, Option<&str>, Option<&str>, &str); 4] = [
        (
            BotGroupMessageAuthor::Owner,
            None,
            None,
            "Can we ship GPUI 1.0.0 today? The release gate is green.",
        ),
        (
            BotGroupMessageAuthor::Bot,
            Some("bot_alpha"),
            Some("Alpha Bot"),
            "Yes — packaging, PTY and real-agent smoke checks are all passing.",
        ),
        (
            BotGroupMessageAuthor::Owner,
            None,
            None,
            "Great, attach the verification summary for the owner.",
        ),
        (
            BotGroupMessageAuthor::Bot,
            Some("bot_beta"),
            Some("Second Helper"),
            "Summary ready: screenshots, reconnect and installer checks passed.",
        ),
    ];
    for (index, (author, bot_id, bot_name, text)) in entries.into_iter().enumerate() {
        let message = BotGroupMessage {
            id: format!("gmsg_e2e_{}", index + 1),
            client_message_id: None,
            sequence: index as u64 + 1,
            author,
            bot_id: bot_id.map(str::to_string),
            bot_name: bot_name.map(str::to_string),
            text: text.to_string(),
            hop_count: 0,
            created_at: now + index as u64 * 1000,
            extra: serde_json::Map::new(),
        };
        manager
            .store()
            .append_message(&home, &message)
            .map_err(|error| format!("seed group message: {error}"))?;
    }
    Ok(())
}

#[cfg(any(test, feature = "test-fixtures"))]
/// Seeded Workflows fixture (template + run paused at the human gate).
fn fixture_workflows_content() -> Result<(PathBuf, Arc<dyn WorkflowsBackend>), String> {
    let fixture = mt_gpui_workflows::headless::build_fixture("shell")?;
    let data_dir = fixture.data_dir.clone();
    let backend = fixture.backend.clone();
    let _ = std::fs::remove_dir_all(&fixture.project_dir);
    Ok((data_dir, backend))
}

#[cfg(any(test, feature = "test-fixtures"))]
/// Real engine backend over a private temp dir with a no-op step host: seeds
/// built-in templates and never launches agent sessions or touches user data.
fn fixture_workflows_backend() -> Result<(PathBuf, Arc<dyn WorkflowsBackend>), String> {
    let dir = mt_gpui_workflows::headless::temp_fixture_dir("shell-workflows")?;
    let host: Arc<dyn StepSessionHost> = Arc::new(NoopStepHost::empty());
    let backend: Arc<dyn WorkflowsBackend> = Arc::new(EngineBackend::new(&dir, host, false));
    Ok((dir, backend))
}

#[cfg(not(any(test, feature = "test-fixtures")))]
fn isolated_temp_dir(label: &str) -> Result<PathBuf, String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "mt-gpui-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).map_err(|error| format!("create temp dir: {error}"))?;
    Ok(dir)
}

#[cfg(not(any(test, feature = "test-fixtures")))]
fn fixture_backends_inner() -> Result<FixtureBackendsTuple, String> {
    let dir = isolated_temp_dir("shell")?;
    let service = BotsService::new_for_test(dir.clone(), Arc::new(SilentAutomationRunner));
    let bots = Arc::clone(&service);
    let groups = GroupsBackend::with_bots_service(&dir, service);
    let workflows_dir = isolated_temp_dir("shell-workflows")?;
    let host: Arc<dyn StepSessionHost> = Arc::new(NoopStepHost::empty());
    let workflows: Arc<dyn WorkflowsBackend> =
        Arc::new(EngineBackend::new(&workflows_dir, host, false));
    Ok((dir, bots, groups, workflows_dir, workflows))
}

struct LiveServices {
    bots: Result<Arc<BotsService>, String>,
    groups: Result<GroupsBackend, String>,
    workflows: Result<Arc<dyn WorkflowsBackend>, String>,
}

static LIVE_SERVICES: OnceLock<LiveServices> = OnceLock::new();

/// Initialize the process-global plugin services once and return view backends.
pub fn live_backends(data_dir: &Path, plugins: &PluginSettings) -> PluginBackends {
    let services = LIVE_SERVICES.get_or_init(|| init_live_services(data_dir, plugins));
    PluginBackends {
        bots: services.bots.clone(),
        groups: services.groups.clone(),
        workflows: services.workflows.clone(),
        fixture_dir: None,
        workflows_fixture_dir: None,
    }
}

fn init_live_services(data_dir: &Path, plugins: &PluginSettings) -> LiveServices {
    let (http_url, http_token) = mt_core::orchestration::http_endpoint().unwrap_or_default();
    mt_plugin_bots::init(
        data_dir.to_path_buf(),
        http_url,
        http_token,
        include_str!("../../../extensions/mt-bot.mjs"),
        plugins.bots,
    );
    mt_plugin_groups::init(plugins.bots && plugins.groups);
    mt_plugin_workflows::init(data_dir.to_path_buf(), plugins.workflows);
    resolve_live_services(
        data_dir,
        plugins,
        mt_plugin_bots::service(),
        mt_plugin_groups::service(),
        mt_core::host_spi::step_session_host(),
    )
}

/// Select the Bots / Groups backends from already-initialized plugin services.
/// Split out so plugin-enabled and fallback behavior stay unit-testable without
/// touching the process-global `OnceLock`s.
fn resolve_live_services(
    data_dir: &Path,
    plugins: &PluginSettings,
    bots_service: Option<&Arc<BotsService>>,
    groups_service: Option<&Arc<GroupsService>>,
    step_host: Option<Arc<dyn StepSessionHost>>,
) -> LiveServices {
    let bots = if !plugins.bots {
        Err(PLUGIN_DISABLED_BOTS.to_string())
    } else {
        match bots_service {
            Some(service) if service.is_enabled() => {
                let backend = Arc::clone(service);
                Ok(backend)
            }
            Some(_) => Err(PLUGIN_DISABLED_BOTS.to_string()),
            None => Err(PLUGIN_INIT_FAILED_BOTS.to_string()),
        }
    };

    let groups = if !(plugins.bots && plugins.groups) {
        Err(PLUGIN_DISABLED_GROUPS.to_string())
    } else if let Some(service) = groups_service.filter(|service| service.is_enabled()) {
        Ok(GroupsBackend::with_service(data_dir, Arc::clone(service)))
    } else if let Some(service) = bots_service.filter(|service| service.is_enabled()) {
        // The groups plugin global may be absent/disabled, but the Bots service
        // is enough to construct a dispatch-capable GroupsBackend directly.
        Ok(GroupsBackend::with_bots_service(data_dir, Arc::clone(service)))
    } else {
        Err(PLUGIN_INIT_FAILED_GROUPS.to_string())
    };

    let workflows = resolve_workflows_backend(data_dir, plugins, step_host);

    LiveServices {
        bots,
        groups,
        workflows,
    }
}

/// Select the Workflows backend. Split out from [`live_backends`] so disabled /
/// missing-host behavior stays unit-testable without touching real user data.
fn resolve_workflows_backend(
    data_dir: &Path,
    plugins: &PluginSettings,
    host: Option<Arc<dyn StepSessionHost>>,
) -> Result<Arc<dyn WorkflowsBackend>, String> {
    if !plugins.workflows {
        return Err(PLUGIN_DISABLED_WORKFLOWS.to_string());
    }
    let Some(host) = host else {
        return Err(PLUGIN_INIT_FAILED_WORKFLOWS.to_string());
    };
    if let Some(backend) = EngineBackend::from_global() {
        return Ok(Arc::new(backend));
    }
    Ok(Arc::new(EngineBackend::new(data_dir, host, false)))
}

/// Live-toggle the Bots service (settings panel/menu) and return a dispatch
/// backend for a view that was not built at startup. `mt_plugin_bots::init` is
/// process-global and runs once; `set_enabled` flips the already-created
/// service and starts or stops the automation scheduler with it.
pub fn live_toggle_bots(enabled: bool) -> Result<Arc<BotsService>, String> {
    mt_plugin_bots::set_enabled(enabled);
    if !enabled {
        return Err(PLUGIN_DISABLED_BOTS.to_string());
    }
    match mt_plugin_bots::service() {
        Some(service) if service.is_enabled() => {
            Ok(Arc::clone(service))
        }
        Some(_) => Err(PLUGIN_DISABLED_BOTS.to_string()),
        None => Err(PLUGIN_INIT_FAILED_BOTS.to_string()),
    }
}

/// Live-toggle Groups (requires Bots) and return a backend for the surface.
/// Falls back to constructing from the Bots service when the Groups global was
/// initialized disabled, matching `resolve_live_services`.
pub fn live_toggle_groups(
    data_dir: &Path,
    bots: bool,
    groups: bool,
) -> Result<GroupsBackend, String> {
    mt_plugin_groups::set_enabled(bots && groups);
    if !(bots && groups) {
        return Err(PLUGIN_DISABLED_GROUPS.to_string());
    }
    if let Some(service) = mt_plugin_groups::service().filter(|service| service.is_enabled()) {
        return Ok(GroupsBackend::with_service(data_dir, Arc::clone(service)));
    }
    if let Some(service) = mt_plugin_bots::service().filter(|service| service.is_enabled()) {
        return Ok(GroupsBackend::with_bots_service(data_dir, Arc::clone(service)));
    }
    Err(PLUGIN_INIT_FAILED_GROUPS.to_string())
}

/// Build a Workflows backend live when the plugin was off at startup and the
/// step-session host is already registered (normal launches call
/// `crate::chat::init_backend()` before views are built).
pub fn live_workflows_backend(data_dir: &Path) -> Result<Arc<dyn WorkflowsBackend>, String> {
    let Some(host) = mt_core::host_spi::step_session_host() else {
        return Err(PLUGIN_INIT_FAILED_WORKFLOWS.to_string());
    };
    mt_plugin_workflows::init(data_dir.to_path_buf(), true);
    if let Some(backend) = EngineBackend::from_global() {
        return Ok(Arc::new(backend));
    }
    Ok(Arc::new(EngineBackend::new(data_dir, host, false)))
}

const PLUGIN_DISABLED_BOTS: &str = "Bots plugin is disabled. Enable Bots in Settings → Plugins to use this surface.";
const PLUGIN_INIT_FAILED_BOTS: &str = "Bots plugin failed to initialize. Check the app logs and restart the app.";
const PLUGIN_DISABLED_GROUPS: &str = "Groups plugin is disabled. Enable Bots and Groups in Settings → Plugins to use this surface.";
const PLUGIN_INIT_FAILED_GROUPS: &str = "Groups plugin could not initialize because the Bots service is unavailable. Check the app logs and restart the app.";
const PLUGIN_DISABLED_WORKFLOWS: &str = "Workflows plugin is disabled. Enable Workflows in Settings → Plugins to use this surface.";
const PLUGIN_INIT_FAILED_WORKFLOWS: &str = "Workflows plugin failed to initialize because the step session host is unavailable. Check the app logs and restart the app.";

#[cfg(test)]
mod tests {
    use super::*;
    use mt_core::types::PluginSettings;
    use mt_gpui_groups::BackendMode;

    fn temp_dir(label: &str) -> PathBuf {
        
        mt_gpui_bots::headless::temp_fixture_dir(label).expect("create fixture dir")
    }

    #[test]
    fn smoke_and_headless_use_isolated_fixture_while_normal_runs_are_live() {
        assert_eq!(plugin_mode(true, false), PluginMode::Fixture);
        assert_eq!(plugin_mode(false, true), PluginMode::Fixture);
        assert_eq!(plugin_mode(true, true), PluginMode::Fixture);
        assert_eq!(plugin_mode(false, false), PluginMode::Live);
    }

    #[test]
    fn fixture_backends_are_isolated_and_dispatch_capable() {
        let backends = fixture_backends();
        let bots = backends.bots.expect("fixture bots backend");
        let groups = backends.groups.expect("fixture groups backend");
        let dir = backends.fixture_dir.expect("fixture dir");
        assert!(dir.starts_with(std::env::temp_dir()));
        assert_eq!(groups.data_dir(), dir.as_path());
        assert_eq!(groups.mode(), BackendMode::Dispatch);
        let snapshot = bots.snapshot();
        assert_eq!(snapshot.bots.len(), 2);
        assert!(groups.list_groups().expect("groups list").is_empty());
        let workflows = backends.workflows.expect("fixture workflows backend");
        let workflows_dir = backends
            .workflows_fixture_dir
            .expect("workflows fixture dir");
        assert!(workflows_dir.starts_with(std::env::temp_dir()));
        assert_ne!(workflows_dir, dir);
        let wf_snapshot = workflows.snapshot().expect("workflows fixture snapshot");
        assert!(wf_snapshot.templates.iter().any(|t| t.builtin));
        assert!(wf_snapshot.runs.is_empty());
        assert!(workflows.projects().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&workflows_dir);
    }

    #[test]
    fn live_resolution_uses_groups_service_when_present() {
        let dir = temp_dir("select-live");
        let bots = BotsService::new_for_test(dir.clone(), Arc::new(SilentAutomationRunner));
        let groups_service = GroupsService::new(Arc::clone(&bots), true);
        let plugins = PluginSettings::default();
        let services =
            resolve_live_services(&dir, &plugins, Some(&bots), Some(&groups_service), None);
        let backend = services.bots.expect("bots backend");
        assert_eq!(backend.snapshot().bots.len(), 0);

        let groups = services.groups.expect("groups service backend");
        assert_eq!(groups.mode(), BackendMode::Dispatch);
        assert_eq!(groups.data_dir(), dir.as_path());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_resolution_reports_actionable_errors_when_disabled_or_uninitialized() {
        let dir = temp_dir("select-errors");
        let disabled = PluginSettings {
            bots: false,
            groups: false,
            workflows: true,
            pptx_reviewer: true,
        };
        let bots = BotsService::new_for_test(dir.clone(), Arc::new(SilentAutomationRunner));
        let services = resolve_live_services(&dir, &disabled, Some(&bots), None, None);
        assert!(services.bots.err().expect("bots error").contains("disabled"));
        assert!(services.groups.err().expect("groups error").contains("disabled"));

        let enabled = PluginSettings::default();
        let services = resolve_live_services(&dir, &enabled, None, None, None);
        assert!(services.bots.err().expect("bots error").contains("failed to initialize"));
        assert!(services.groups.err().expect("groups error").contains("unavailable"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_resolution_falls_back_to_groups_backend_from_bots_service() {
        let dir = temp_dir("select-fallback");
        let bots = BotsService::new_for_test(dir.clone(), Arc::new(SilentAutomationRunner));
        let plugins = PluginSettings::default();
        let services = resolve_live_services(&dir, &plugins, Some(&bots), None, None);
        let groups = services.groups.expect("groups backend");
        assert_eq!(groups.mode(), BackendMode::Dispatch);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workflows_backend_reports_disabled_and_missing_host_errors() {
        let dir = temp_dir("workflows-errors");
        let disabled = PluginSettings {
            workflows: false,
            ..Default::default()
        };
        let error = resolve_workflows_backend(&dir, &disabled, None)
            .err()
            .expect("disabled workflows error");
        assert!(error.contains("disabled"));
        assert!(error.contains("Workflows"));
        assert!(error.contains("Settings"));

        let enabled = PluginSettings::default();
        let error = resolve_workflows_backend(&dir, &enabled, None)
            .err()
            .expect("missing host error");
        assert!(error.contains("failed to initialize"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn workflows_backend_uses_supplied_host_and_temp_store() {
        let dir = temp_dir("workflows-live");
        let plugins = PluginSettings::default();
        let host: Arc<dyn StepSessionHost> = Arc::new(NoopStepHost::with_project(
            "proj_1",
            "Demo Repo",
            "C:/work/demo",
        ));
        let backend = resolve_workflows_backend(&dir, &plugins, Some(host))
            .expect("workflows backend");
        let snapshot = backend.snapshot().expect("snapshot");
        assert!(snapshot.templates.iter().any(|t| t.builtin));
        assert!(snapshot.runs.is_empty());
        let projects = backend.projects();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].id, "proj_1");
        assert!(dir.starts_with(std::env::temp_dir()));
        assert!(snapshot.templates.len() >= 3);
        assert_eq!(backend.models(None).expect("models")["pi"].as_array().map(|a| !a.is_empty()), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_fixture_seeds_group_conversation_and_workflow_run() {
        let dir = temp_dir("content-fixture");
        seed_fixture_groups(&dir).expect("seed fixture groups");
        let manager = mt_plugin_groups::groups::GroupManager::open(&dir);
        assert_eq!(manager.list_groups().len(), 1);
        let group = &manager.list_groups()[0];
        assert_eq!(group.name, "Release Room");
        let home = PathBuf::from(&group.home_path);
        let (messages, _) =
            mt_plugin_groups::groups::read_all_group_messages_from(&home).expect("messages");
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].author, mt_plugin_groups::groups::BotGroupMessageAuthor::Owner);
        let _ = std::fs::remove_dir_all(&dir);

        let (workflows_dir, backend) = fixture_workflows_content().expect("content workflows");
        let snapshot = backend.snapshot().expect("snapshot");
        assert_eq!(snapshot.runs.len(), 1);
        assert_eq!(snapshot.runs[0].status, mt_gpui_workflows::workflow_types::WorkflowRunStatus::WaitingGate);
        let _ = std::fs::remove_dir_all(&workflows_dir);
    }
}
