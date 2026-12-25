//! Dynamic system preamble and environment variable builders for Bot sessions.

use std::fs;
use std::path::Path;

use super::local_tools::{format_gh_preamble_section, gh_status_for_preamble, GhAuthStatus};
use super::types::{BotRecord, BotSessionRole};

pub const MAX_MEMORY_CHARS: usize = 8_000;
pub const MEMORY_TRUNCATION_NOTE: &str = "... [truncated: keep MEMORY.md concise and move details to memory/*.md]";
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
fn budgeted_memory(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_MEMORY_CHARS { return trimmed.to_string(); }
    let end = trimmed.char_indices().nth(MAX_MEMORY_CHARS).map(|(idx, _)| idx).unwrap_or(trimmed.len());
    let slice = &trimmed[..end];
    let head = slice.rfind('\n').filter(|&pos| pos > 0).map(|pos| slice[..pos].trim_end()).unwrap_or_else(|| slice.trim_end());
    format!("{head}\n{MEMORY_TRUNCATION_NOTE}")
}
pub fn automation_rules(_is_tidy_up: bool) -> &'static str {
    concat!(
        "## Headless Automation Rules (Quiet Protocol)\n- Background run with no interactive owner watching: act autonomously, log durable findings to `memory/*.md` or items via `mt-bot.mjs`, and escalate blocking decisions with `item ask` (`needs_you`).\n",
        "- Quiet protocol: if nothing is actionable and no owner attention is needed, respond with exactly `NO_REPLY` and nothing else.\n")
}

pub fn memory_tidy_up_rules() -> &'static str {
    concat!(
        "## Memory Tidy-up Rules\n- Edit only `MEMORY.md` and `memory/*.md` inside your own bot home; never touch linked project code, git state, or external files.\n",
        "- Deduplicate stale entries, distill dated notes into concise one-line facts in `MEMORY.md`, and respond `NO_REPLY` if memory is already clean.\n")
}
pub fn build_preamble_with_gh_and_role(
    bot: &BotRecord, peers: &[BotRecord], bot_cmd: Option<&str>, role: BotSessionRole,
    extra_automation_rules: bool, _is_tidy_up: bool, gh_status: Option<&GhAuthStatus>,
) -> String {
    let home = Path::new(&bot.home_path);
    let soul = fs::read_to_string(home.join("SOUL.md")).unwrap_or_default();
    let memory = fs::read_to_string(home.join("MEMORY.md")).unwrap_or_default();
    let cmd = bot_cmd.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("node \"$MT_BOT_SCRIPT\"");
    let role_suffix = if bot.role.trim().is_empty() { String::new() } else { format!(", role: {}", bot.role.trim()) };

    let mut out = format!(
        "## MultiTerminals Bot Identity\nYou are **{}** (id: `{}`{role_suffix}).\nHome directory: `{}`\n\n",
        bot.name, bot.id, bot.home_path
    );
    push_section(&mut out, &super::projects::format_linked_projects_section(&bot.linked_projects, &super::workspaces::read(home), super::now_ms()));
    push_section(&mut out, &format_mounted_skills_section(home));
    push_section(&mut out, &format_local_skills_section(home));
    let roster = super::handoff::format_roster_section(peers, &bot.id);
    if !roster.trim().is_empty() { out.push_str(roster.trim_end()); out.push_str("\n\n"); }
    if !soul.trim().is_empty() { out.push_str("## SOUL.md\n"); out.push_str(soul.trim()); out.push_str("\n\n"); }
    let memory = budgeted_memory(&memory);
    if !memory.is_empty() { out.push_str("## MEMORY.md\n"); out.push_str(&memory); out.push_str("\n\n"); }

    out.push_str(&format!(
        "## Bot CLI: {cmd}\n\
         profile; memory read|append --text <t>; memory note --name <date|slug> --text <t> [--overwrite]\n\
         item list [--status <s>]; item create --title <t> [--description <d>] [--status <s>] [--priority low|normal|high|urgent]; item update --id <id> [--status <s>] [--priority <p>] [--note <t>] [--artifact <path>]; item ask --prompt <q> [--title <t>] [--id <id>] [--options <a,b,c>]\n\
         automation list|create --title <t> --prompt <p> --kind cron|interval|once --expr <e> [--disabled]|toggle --id <id> --enabled <true|false>|delete --id <id>\n\
         roster; handoff --to <bot|folder> --title <t> --message <m> [--kind handoff|question|status] [--priority <p>]; handoffs [--direction inbox|outbox|all]\n\
         suggest --title <t> [--rationale <r>|--project <p>|--priority <p>]; tools list|test|propose\n\
         threads [--all]; thread close --id <id>; main reset\n\
         ## Asking the Owner\n\
         chat `ask_user_question` (clickable option cards; recommended first, one call, no prose lists); mt-bot item ask (needs_you) for blocking decisions/approvals.\n"
    ));
    if let Some(gh) = gh_status {
        let gh_section = format_gh_preamble_section(gh);
        if !gh_section.is_empty() { out.push('\n'); out.push_str(&gh_section); }
    }
    if role == BotSessionRole::Main && !extra_automation_rules { out.push_str(main_coordinator_prompt()); }
    out
}

pub fn main_coordinator_prompt() -> &'static str {
    concat!(
        "\n## Main Coordinator Thread Rules\nMain: triage, answer SOUL/MEMORY/items, quick checks (mt-bot threads, mt-orch list), manage items/automations/handoffs; no long coding/debug/test/multi-step.\n",
        "- **Mandatory delegation to Task Threads**: edit/fix/research/build/test/refactor/multi-step -> mt-orch spawn --task <task> --cwd <path> [--item <id>]; --worktree for git changes/builds (not read-only).\n- No repo poking; mt-orch list/send --to <id>; after spawn+link reply 1-2 lines, end turn (no polling).\n",
        "- $MT_BOT_HOME notes/skills only; no repos/worktrees/deps.\n- Task done/fail: report + update item/MEMORY; ask: mt-orch send --to <id> or owner (ask_user_question / async mt-bot item ask), forward.\n- Pinned: save MEMORY.md; mt-bot main reset on growth/owner ask.\n")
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
    let mut out = String::from("## Mounted Project Skills\nThe linked-project skills below are mounted in your bot home under `.agents/skills/<name>/SKILL.md` (and mirrored under `.claude/skills/<name>/SKILL.md`):\n");
    for e in mounted {
        let project = if e.project_name.trim().is_empty() { e.project_id.as_str() } else { e.project_name.as_str() };
        out.push_str(&format!("- `{}` (from **{project}**, mode: `{}`) — `.agents/skills/{}/SKILL.md`\n", e.mount_name, e.mode.as_str(), e.mount_name));
    }
    out
}

fn format_local_skills_section(bot_home: &Path) -> String {
    let skills = super::store::list_bot_local_skills(bot_home);
    if skills.is_empty() { return String::new(); }
    let mut out = String::from("## Bot Starter & Local Skills\nThe skills below live in your bot home under `skills/<name>/SKILL.md`. Read the relevant `SKILL.md` before matching tasks:\n");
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
        assert!(preamble.contains("blocking decisions/approvals"));
        assert!(preamble.contains("mt-bot item ask"));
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

    #[test]
    fn memory_is_capped_at_a_line_boundary_with_one_note() {
        let dir = std::env::temp_dir().join(format!(
            "mt-bots-preamble-memory-cap-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut bot = sample_bot();
        bot.home_path = dir.to_string_lossy().into_owned();

        let short = "# Memory\n\nsmall fact\n";
        fs::write(dir.join("MEMORY.md"), short).unwrap();
        let plain = build_preamble_with_gh(&bot, &[], None, false, false, None);
        assert!(plain.contains("## MEMORY.md\n# Memory\n\nsmall fact"));
        assert!(!plain.contains(MEMORY_TRUNCATION_NOTE));

        let oversized = (0..700).map(|i| format!("fact line {i:04}")).collect::<Vec<_>>().join("\n");
        assert!(oversized.chars().count() > MAX_MEMORY_CHARS);
        fs::write(dir.join("MEMORY.md"), &oversized).unwrap();
        let capped = build_preamble_with_gh(&bot, &[], None, false, false, None);
        let start = capped.find("## MEMORY.md\n").expect("memory section") + "## MEMORY.md\n".len();
        let end = capped.find(&format!("\n{MEMORY_TRUNCATION_NOTE}")).expect("note line");
        let body = &capped[start..end];
        assert!(body.chars().count() <= MAX_MEMORY_CHARS, "body cap exceeded: {}", body.chars().count());
        assert!(body.ends_with("fact line 0000") || body.lines().all(|line| !line.is_empty()));
        assert_eq!(capped.matches(MEMORY_TRUNCATION_NOTE).count(), 1);
        // Truncation lands on a complete line, never mid-line.
        for line in body.lines() {
            assert!(line.starts_with("fact line ") && line.len() == 14, "partial line: {line:?}");
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rust_cli_asking_and_main_rules_stay_within_budget() {
        let preamble = build_preamble_with_gh(&sample_bot(), &[], None, false, false, None);
        let cli_start = preamble.find("## Bot CLI").expect("cli section");
        let main_rules = main_coordinator_prompt();
        let core_chars = preamble[cli_start..].chars().count() + main_rules.chars().count();
        assert!(
            core_chars <= 1_800,
            "Rust Bot CLI + Asking + Main rules should stay <= 1800 chars (got {core_chars})"
        );
        for needle in [
            "mt-orch spawn --task",
            "--worktree",
            "mt-bot item ask",
            "Mandatory delegation to Task Threads",
            "ask_user_question",
        ] {
            assert!(preamble.contains(needle) || main_rules.contains(needle), "missing {needle}");
        }
    }
}
