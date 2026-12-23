//! Dynamic system preamble and environment variable builders for Bot sessions.

use std::fs;
use std::path::Path;

use super::local_tools::{format_gh_preamble_section, gh_status_for_preamble, GhAuthStatus};
use super::types::{BotRecord, BotSessionRole};

#[allow(dead_code)]
pub fn build_preamble(bot: &BotRecord, bot_cmd: Option<&str>, extra_automation_rules: bool) -> String {
    build_preamble_with_peers(bot, &[], bot_cmd, extra_automation_rules, false)
}

pub fn build_preamble_with_peers(bot: &BotRecord, peers: &[BotRecord], bot_cmd: Option<&str>, extra_automation_rules: bool, is_tidy_up: bool) -> String {
    build_preamble_for_role(bot, peers, bot_cmd, BotSessionRole::Chat, extra_automation_rules, is_tidy_up)
}

pub fn build_preamble_for_role(bot: &BotRecord, peers: &[BotRecord], bot_cmd: Option<&str>, role: BotSessionRole, extra_automation_rules: bool, is_tidy_up: bool) -> String {
    let gh = gh_status_for_preamble();
    build_preamble_with_gh_and_role(bot, peers, bot_cmd, role, extra_automation_rules, is_tidy_up, gh.as_ref())
}

pub fn build_preamble_with_gh(bot: &BotRecord, peers: &[BotRecord], bot_cmd: Option<&str>, extra_automation_rules: bool, is_tidy_up: bool, gh_status: Option<&GhAuthStatus>) -> String {
    build_preamble_with_gh_and_role(bot, peers, bot_cmd, BotSessionRole::Chat, extra_automation_rules, is_tidy_up, gh_status)
}

fn push_section(out: &mut String, section: &str) {
    if !section.is_empty() {
        out.push_str(section);
        if !out.ends_with("\n\n") { out.push('\n'); }
    }
}

pub fn build_preamble_with_gh_and_role(
    bot: &BotRecord, peers: &[BotRecord], bot_cmd: Option<&str>, role: BotSessionRole,
    extra_automation_rules: bool, is_tidy_up: bool, gh_status: Option<&GhAuthStatus>,
) -> String {
    let home = Path::new(&bot.home_path);
    let soul = fs::read_to_string(home.join("SOUL.md")).unwrap_or_default();
    let memory = fs::read_to_string(home.join("MEMORY.md")).unwrap_or_default();
    let cmd = bot_cmd.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("node \"$MT_BOT_SCRIPT\"");
    let role_suffix = if bot.role.trim().is_empty() { String::new() } else { format!(", role: {}", bot.role.trim()) };

    let mut out = format!("## MultiTerminals Bot Identity\nYou are **{}** (id: `{}`{role_suffix}).\nHome directory: `{}`\n\n", bot.name, bot.id, bot.home_path);
    push_section(&mut out, &super::projects::format_linked_projects_section(&bot.linked_projects, &super::workspaces::read(home), super::now_ms()));
    push_section(&mut out, &format_mounted_skills_section(home));
    push_section(&mut out, &format_local_skills_section(home));
    let roster = super::handoff::format_roster_section(peers, &bot.id);
    if !roster.trim().is_empty() { out.push_str(roster.trim_end()); out.push_str("\n\n"); }
    if !soul.trim().is_empty() { out.push_str("## SOUL.md\n"); out.push_str(soul.trim()); out.push_str("\n\n"); }
    if !memory.trim().is_empty() { out.push_str("## MEMORY.md\n"); out.push_str(memory.trim()); out.push_str("\n\n"); }

    out.push_str(&format!(
        "## Bot Bridge CLI (`mt-bot.mjs`)\n\
         Run commands with `{cmd}` (also available in `$MT_BOT_CMD`):\n\
         - `{cmd} profile` — show your profile and linked projects\n\
         - `{cmd} memory read` — read `SOUL.md`, `MEMORY.md`, and list `memory/*.md`\n\
         - `{cmd} memory append --text <text|->` — append a durable fact to `MEMORY.md`\n\
         - `{cmd} memory note --name <YYYY-MM-DD|slug> --text <text|-> [--overwrite]` — append to or overwrite a note in `memory/`\n\
         - `{cmd} item list [--status planned|working|waiting|needs_you|done|canceled]` — list your work items\n\
         - `{cmd} item create --title <title> [--description <text|->] [--status <status>] [--priority low|normal|high|urgent]` — create a work item\n\
         - `{cmd} item update --id <item_id> [--status <status>] [--priority <p>] [--note <text|->] [--artifact <path>]` — update a work item\n\
         - `{cmd} item ask --prompt <question|-> [--title <title>] [--id <item_id>] [--options <a,b,c>]` — ask the owner a decision question (`needs_you`)\n\
         - `{cmd} automation list` — list your scheduled automations\n\
         - `{cmd} automation create --title <title> --prompt <text|-> --kind cron|interval|once --expr <expr> [--disabled]` — create an automation\n\
         - `{cmd} automation toggle --id <automation_id> --enabled <true|false>` — enable or disable an automation\n\
         - `{cmd} automation delete --id <automation_id>` — delete an automation\n\
         - `{cmd} roster` — list local peer bots and their roles\n\
         - `{cmd} handoff --to <bot-id|name|folder> --title <title> --message <text|-> [--kind handoff|question|status] [--priority low|normal|high|urgent]` — hand off a task, question, or status update to another local bot\n\
         - `{cmd} handoffs [--direction inbox|outbox|all]` — inspect recent cross-bot handoffs\n\
         - `{cmd} threads [--all]` — list your threads (`--all` includes archived Task and Main threads)\n\
         - `{cmd} thread close --id <thread_id>` — close a non-Main thread (deletes finished/abandoned Task or Chat threads; Main is protected and cannot be closed)\n\
         - `{cmd} main reset` — archive the current Main thread and rotate to a fresh Main context\n\
         \n## Asking the Owner\n\
         - A choice you need from the owner *inside this conversation*: call the `ask_user_question` tool. It renders as clickable option cards, so the owner answers by clicking instead of retyping your prose.\n\
         - One question per entry, options as concrete labels, and put the option you recommend first. Ask the whole set in one call rather than one call per question.\n\
         - `mt-bot item ask` (`needs_you`) is for decisions that block a run or need approval while the owner is not in the conversation — not for choices you are discussing right now.\n"
    ));
    if let Some(gh) = gh_status {
        let gh_section = format_gh_preamble_section(gh);
        if !gh_section.is_empty() { out.push('\n'); out.push_str(&gh_section); }
    }
    if role == BotSessionRole::Main && !extra_automation_rules && !is_tidy_up { out.push_str(main_coordinator_prompt()); }
    if extra_automation_rules {
        out.push_str(
            "\n## Headless Automation Rules (Quiet Protocol)\n\
             - This turn was triggered automatically in the background without an interactive user watching.\n\
             - Perform your check autonomously, log durable findings to `memory/*.md` or work items via `mt-bot.mjs`, and escalate decisions with `item ask` (`needs_you`).\n\
             - **Quiet protocol**: If there is nothing actionable to report and no owner attention is needed, respond with the exact single token `NO_REPLY` and nothing else so this run completes quietly without disturbing the owner.\n"
        );
    }
    if is_tidy_up {
        out.push_str(
            "\n## Memory Tidy-up Rules\n\
             - Restrict edits strictly to `MEMORY.md` and `memory/*.md` inside your own bot home directory.\n\
             - Do NOT modify any linked project source code, git state, or external files during a tidy-up run.\n\
             - Deduplicate stale entries, distill dated notes into concise one-line facts in `MEMORY.md`, and respond with `NO_REPLY` if memory is already clean.\n"
        );
    }
    out
}

pub fn main_coordinator_prompt() -> &'static str {
    "\n## Main Coordinator Thread Rules\n\
     - You are the **Main Coordinator** for this bot. Stay responsive to the owner, triage requests, track items/memory, and dispatch execution to background Task Threads (`mt-orch`) — **never** tie up Main doing long implementation, debugging, testing, or multi-step repo work directly.\n\
     - **Handle directly in Main**: Answer questions from `SOUL.md`/`MEMORY.md`/items, run quick single-step read-only checks (status, small file lookup, `mt-bot threads`, `mt-orch list`), update `MEMORY.md`/`memory/*.md`, and manage items/automations/handoffs via `mt-bot`.\n\
     - **Mandatory delegation to Task Threads**: Any code edit, bug fix, investigation across a repository, build/test run, refactor, or multi-step work **must** be dispatched as a background Task Thread via `mt-orch spawn --task <prompt> --cwd <project_path> [--item <item_id>]`.\n\
     - **Worktree default**: For code modifications, fixes, or builds in a git repository, pass `--worktree` by default so the Task Thread runs in an isolated git worktree without disturbing the owner's working tree. For read-only research or non-git tasks, omit `--worktree` and run in `--cwd <project_path>`.\n\
     - **Do not poke around the repo before dispatching**: When a request clearly belongs to a Task Thread, do not run exploratory `ls`, `git log`, `grep`, or file reads in Main first — state the objective clearly in `--task` and let the worker investigate.\n\
     - **Check live workers first**: Run `mt-orch list` before spawning a second worker on the same project or item; prefer `mt-orch send --to <id>` to follow up on an active Task Thread.\n\
     - **Bot home is notes-only**: Never clone repos, create worktrees, or install project dependencies inside `$MT_BOT_HOME` — keep it strictly for `SOUL.md`, `MEMORY.md`, `memory/*.md`, and skills.\n\
     - **Immediate handoff & turn end**: Once Task Thread(s) are spawned (and linked to work items), reply concisely in 1–2 lines stating what was started and **end your turn immediately**. Never sleep or poll waiting for workers.\n\
     - **Waking on Task updates & questions**: When a Task Thread finishes or fails, Main wakes automatically — synthesize the result, update the item and `MEMORY.md` if durable, and report concisely to the owner. When a Task Thread calls `ask`, Main wakes first: answer via `mt-orch send --to <id>` if your memory already decides it, otherwise ask the owner (`ask_user_question` in chat, or `mt-bot item ask` when async) and forward the answer.\n\
     - **Context hygiene**: This Main thread stays pinned and cannot be closed; when context grows large or the owner asks to start fresh, persist durable state to `MEMORY.md` and run `mt-bot main reset` (or let the owner click Reset Main).\n"
}

pub fn env_for_bot(bot: &BotRecord, session_id: &str, http_url: &str, http_token: &str, script_path: &Path) -> Vec<(String, String)> {
    let script_str = script_path.display().to_string();
    vec![
        ("MT_BOT_ID".into(), bot.id.clone()),
        ("MT_BOT_SESSION_ID".into(), session_id.into()),
        ("MT_BOT_SESSION_ROLE".into(), bot.session_role(session_id).as_str().into()),
        ("MT_BOT_HOME".into(), bot.home_path.clone()),
        ("MT_BOT_URL".into(), http_url.into()),
        ("MT_BOT_TOKEN".into(), http_token.into()),
        ("MT_BOT_CMD".into(), format!("node \"{script_str}\"")),
        ("MT_BOT_SCRIPT".into(), script_str),
    ]
}

fn format_mounted_skills_section(bot_home: &Path) -> String {
    let mounted = super::skills_mount::read_mounted_skills(bot_home);
    if mounted.is_empty() { return String::new(); }
    let mut out = String::from("## Mounted Project Skills\nThe linked-project skills below are actively mounted inside your bot home under `.agents/skills/<name>/SKILL.md` (and mirrored under `.claude/skills/<name>/SKILL.md`) so you can load them directly:\n");
    for e in mounted {
        let project = if e.project_name.trim().is_empty() { e.project_id.as_str() } else { e.project_name.as_str() };
        out.push_str(&format!("- `{}` (from **{project}**, mode: `{}`) — `.agents/skills/{}/SKILL.md`\n", e.mount_name, e.mode.as_str(), e.mount_name));
    }
    out
}

fn format_local_skills_section(bot_home: &Path) -> String {
    let skills = super::store::list_bot_local_skills(bot_home);
    if skills.is_empty() { return String::new(); }
    let mut out = String::from("## Bot Starter & Local Skills\nThe skills below live inside your own bot home under `skills/<name>/SKILL.md`. Read the relevant `SKILL.md` before executing matching tasks:\n");
    for s in skills {
        match s.description {
            Some(desc) => out.push_str(&format!("- `{}` — {desc} (`{}`)\n", s.name, s.rel_path)),
            None => out.push_str(&format!("- `{}` — `{}`\n", s.name, s.rel_path)),
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BotLinkedProject;

    fn sample_bot() -> BotRecord {
        serde_json::from_value(serde_json::json!({
            "id": "bot-test",
            "name": "Reviewer",
            "folder": "reviewer",
            "homePath": "C:/nonexistent-mt-bot-home-for-preamble-test",
            "role": "Code reviewer",
            "avatar": "R",
            "accentColor": "blue",
            "status": "active",
            "agent": "pi",
            "permission": "acceptEdits",
            "createdAt": 1,
            "updatedAt": 1
        }))
        .expect("deserialize sample BotRecord")
    }

    #[test]
    fn preamble_omits_gh_section_when_missing_or_unauthenticated() {
        let bot = sample_bot();

        let none_preamble = build_preamble_with_gh(&bot, &[], None, false, false, None);
        assert!(!none_preamble.contains("## Local GitHub CLI (gh)"));

        let not_installed = GhAuthStatus {
            installed: false,
            authenticated: false,
            account: None,
            checked_at: 1,
        };
        let p1 = build_preamble_with_gh(&bot, &[], None, false, false, Some(&not_installed));
        assert!(!p1.contains("## Local GitHub CLI (gh)"));

        let unauthenticated = GhAuthStatus {
            installed: true,
            authenticated: false,
            account: None,
            checked_at: 2,
        };
        let p2 = build_preamble_with_gh(&bot, &[], None, false, false, Some(&unauthenticated));
        assert!(!p2.contains("## Local GitHub CLI (gh)"));
    }

    #[test]
    fn preamble_includes_gh_section_when_authenticated() {
        let bot = sample_bot();
        let authenticated = GhAuthStatus {
            installed: true,
            authenticated: true,
            account: Some("octocat".into()),
            checked_at: 3,
        };
        let preamble = build_preamble_with_gh(&bot, &[], None, false, false, Some(&authenticated));
        assert!(preamble.contains("## Local GitHub CLI (gh)"));
        assert!(preamble.contains("`octocat`"));
        assert!(preamble.contains("gh pr"));
        assert!(preamble.contains("mt-bot item ask"));
    }

    #[test]
    fn preamble_includes_bot_local_starter_skills_when_present() {
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-preamble-skills-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut bot = sample_bot();
        bot.home_path = dir.to_string_lossy().into_owned();

        let before = build_preamble_with_gh(&bot, &[], None, false, false, None);
        assert!(!before.contains("## Bot Starter & Local Skills"));

        let skill = crate::types::BotStarterSkill {
            name: "release-checklist".into(),
            description: "Verify release readiness locally.".into(),
            content: "---\nname: release-checklist\ndescription: Verify release readiness locally.\n---\n\n# Release Checklist\n".into(),
        };
        crate::store::write_starter_skills(&dir, &[skill]).unwrap();

        let after = build_preamble_with_gh(&bot, &[], None, false, false, None);
        assert!(after.contains("## Bot Starter & Local Skills"));
        assert!(after.contains("`release-checklist`"));
        assert!(after.contains("`skills/release-checklist/SKILL.md`"));
        assert!(after.contains("Verify release readiness locally."));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preamble_tells_the_bot_to_ask_in_cards_and_still_approve_with_items() {
        // The owner's 2026-12-09 complaint: choices were asked as a wall of prose,
        // so the two channels need to be spelled out where the bot reads them.
        let preamble = build_preamble_with_gh(&sample_bot(), &[], None, false, false, None);
        assert!(preamble.contains("## Asking the Owner"));
        assert!(preamble.contains("`ask_user_question`"));
        assert!(preamble.contains("clickable option cards"));
        assert!(preamble.contains("block a run or need approval"));
    }

    #[test]
    fn preamble_inlines_workspace_purposes_under_their_projects() {
        let dir = std::env::temp_dir().join(format!("mt-bots-preamble-workspaces-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut bot = sample_bot();
        bot.home_path = dir.to_string_lossy().into_owned();
        bot.linked_projects = vec![
            BotLinkedProject {
                project_id: "proj_site".into(),
                name: "Site".into(),
                path: "C:/Users/alice/projects/Site".into(),
            },
            BotLinkedProject {
                project_id: "proj_ops".into(),
                name: "Ops".into(),
                path: "C:/Users/alice/projects/Ops".into(),
            },
        ];
        crate::workspaces::set_purpose(&dir, "proj_site", "Project website.", "bot", 1_000).unwrap();

        let preamble = build_preamble_with_gh(&bot, &[], None, false, false, None);
        assert!(preamble.contains("Project website."));
        // The unrecorded project is flagged instead of left for the bot to guess.
        assert!(preamble.contains("no purpose recorded — ask the owner before assuming"));
        assert!(!preamble.contains("Unmatched workspace notes"));

        // A section for a project that is no longer linked surfaces separately.
        crate::workspaces::set_purpose(&dir, "proj_gone", "Old warehouse.", "owner", 2_000).unwrap();
        let after = build_preamble_with_gh(&bot, &[], None, false, false, None);
        assert!(after.contains("Unmatched workspace notes"));
        assert!(after.contains("Old warehouse."));

        let _ = fs::remove_dir_all(&dir);
    }
}
