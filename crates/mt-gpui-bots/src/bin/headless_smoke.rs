//! Headless smoke: loads the fixture store through a real `BotsService` and
//! drives the same action/state pipeline the GPUI view uses (no window, no GPU).
//!
//! Run from the repository root:
//!   `MT_HEADLESS=1 cargo run -p mt-gpui-bots --bin mt-gpui-bots-smoke`
//! or point it at an existing data dir:
//!   `MT_HEADLESS=1 cargo run -p mt-gpui-bots --bin mt-gpui-bots-smoke -- <data_dir>`

use std::path::PathBuf;
use std::sync::Arc;
use mt_gpui_bots::actions::{load_actions_for_bot, BotsAction};
use mt_gpui_bots::headless::{temp_fixture_dir, write_fixture};
use mt_gpui_bots::state::BotsUiState;
use mt_plugin_bots::types::{BotItemPriority, BotItemStatus};
use mt_plugin_bots::BotsService;

fn main() {
    if let Err(err) = run() {
        eprintln!("[smoke] FAILED: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let headless = std::env::var("MT_HEADLESS").as_deref() == Ok("1");
    if !headless {
        eprintln!("note: set MT_HEADLESS=1 to confirm this is a headless smoke run");
    }
    let data_dir = match std::env::args().nth(1) {
        Some(path) => PathBuf::from(path),
        None => {
            let dir = temp_fixture_dir("smoke")?;
            write_fixture(&dir)?;
            dir
        }
    };
    println!("[smoke] data dir: {}", data_dir.display());
    let service = BotsService::new_for_test(
        data_dir.clone(),
        Arc::new(mt_gpui_bots::backend::SilentAutomationRunner),
    );

    let snapshot = service.snapshot();
    let mut state = BotsUiState::new(snapshot);
    println!(
        "[smoke] loaded {} bot(s), {} item(s), {} run(s), {} trigger(s)",
        state.snapshot.bots.len(),
        state.snapshot.items.len(),
        state.snapshot.runs.len(),
        state.snapshot.triggers.len()
    );

    state.run_sync(&service, BotsAction::Refresh, 1000);
    let followups = state
        .selected_bot_id
        .clone()
        .map(|id| load_actions_for_bot(&id))
        .unwrap_or_default();
    for action in followups {
        state.run_sync(&service, action, 1000);
    }
    println!(
        "[smoke] selected={:?} profile_loaded={} mcp_count={} skill_count={}",
        state.selected_bot_id,
        state.profile.is_some(),
        state.mcp_servers.len(),
        state.skills.len()
    );

    // Profile edit + save through the real WORKSPACES.md writer.
    if let Some(bundle) = state.profile.as_mut() {
        bundle.draft.role = "Code review captain".into();
        bundle.purpose_drafts.set("proj_a", "Ship reviewed releases".into());
    }
    for action in state.profile_save_actions()? {
        state.run_sync(&service, action, 1000);
    }

    // Memory append.
    let memory = state.memory_append_action("Smoke check memory note")?;
    state.run_sync(&service, memory, 1000);

    // Item create + answer.
    let create_item = state.item_create_action("Smoke task", "Created by headless smoke", Some(BotItemPriority::High))?;
    state.run_sync(&service, create_item, 1000);
    let item_id = state.snapshot.items.iter().find(|i| i.title == "Smoke task").map(|i| i.id.clone());
    if let Some(item_id) = item_id {
        let answer = state.item_answer_action(&item_id, "Approved by smoke")?;
        state.run_sync(&service, answer, 1000);
        let done = state.item_status_action(&item_id, BotItemStatus::Done);
        state.run_sync(&service, done, 1000);
    }

    // MCP upsert + list.
    state.mcp_form.name = "github".into();
    state.mcp_form.command = "npx".into();
    state.mcp_form.args = "-y @modelcontextprotocol/server-github".into();
    state.mcp_form.env.insert("GITHUB_PERSONAL_ACCESS_TOKEN".into(), "smoke-secret".into());
    let mcp = state.mcp_form_action()?;
    state.run_sync(&service, mcp, 1000);

    // Trigger create.
    state.trigger_form.title = "Smoke trigger".into();
    state.trigger_form.prompt_template = "Inspect smoke event".into();
    let trigger = state.trigger_form_action()?;
    state.run_sync(&service, trigger, 1000);

    // Skill create.
    let skill = state.skill_form_action("smoke-skill", "# Smoke Skill\n\n## Rules\n- Be safe.\n")?;
    state.run_sync(&service, skill, 1000);

    // New bot creation selects the new bot and triggers loads.
    let create_bot = state.create_bot_action("Smoke Bot", mt_plugin_bots::types::BotAgent::Pi)?;
    for action in state.run_sync(&service, create_bot, 1000) {
        state.run_sync(&service, action, 1000);
    }

    // Automation form: pristine schedule stays quiet while empty submit is still rejected.
    state.start_new_automation();
    if state.automation_draft.schedule_error().is_some()
        || !matches!(state.automation_draft.schedule_preview(1000), mt_gpui_bots::model::SchedulePreview::Idle)
    {
        return Err("pristine automation form surfaced a schedule error".into());
    }
    state.automation_draft.title = "Smoke automation".into();
    state.automation_draft.prompt = "Inspect smoke".into();
    if state.automation_save_action().is_ok() {
        return Err("empty automation schedule was accepted".into());
    }
    state.automation_draft.expr = "30m".into();
    state.automation_draft.mark_schedule_touched();
    if state.automation_draft.schedule_error().is_some() {
        return Err("valid automation schedule reported an error".into());
    }
    let automation = state
        .automation_save_action()
        .map_err(|err| format!("valid automation schedule rejected: {err}"))?;
    state.run_sync(&service, automation, 1000);
    if let Some(err) = &state.error {
        return Err(err.clone());
    }
    println!(
        "[smoke] OK: bots={} selected={:?} mcp={} skills={} triggers={} items={}",
        state.snapshot.bots.len(),
        state.selected_bot_id,
        state.mcp_servers.len(),
        state.skills.len(),
        state.snapshot.triggers.len(),
        state.snapshot.items.len()
    );
    println!(
        "[smoke] observability headline: {}",
        state.observability_headline().unwrap_or_else(|| "(none)".to_string())
    );
    Ok(())
}
