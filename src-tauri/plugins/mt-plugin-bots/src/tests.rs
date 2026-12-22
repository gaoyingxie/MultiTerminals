//! Behavioural tests for the bots service.

use super::*;
use crate::hooks::{BotsChatSessionHook, BotsHttpExtension, BotsOrchItemHook};
use crate::mcp_tools::BotMcpTransport;
use crate::types::BotLinkedProject;
use crate::scheduler::{AutomationExecRequest, AutomationExecResult};
use crate::types::BotItemQuestion;
use serde_json::Value;

struct NoopRunner;
impl AutomationRunner for NoopRunner {
    fn execute(&self, _req: AutomationExecRequest) -> Result<AutomationExecResult, String> {
        Ok(AutomationExecResult {
            reply_text: "NO_REPLY".to_string(),
            session_id: None,
            activity: Vec::new(),
            has_transcript: false,
        })
    }
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "mt-bots-svc-{label}-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn bot_lifecycle_template_sessions_and_cleanup() {
    let dir = temp_dir("lifecycle");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    let bot = svc
        .create_bot(BotCreateInput {
            name: "Code Reviewer".to_string(),
            template_id: Some("code-reviewer".to_string()),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(bot.avatar, "CR");
    assert_eq!(bot.accent_color, BotAccentColor::Blue);
    assert_eq!(bot.sessions.len(), 1);
    assert!(Path::new(&bot.home_path).join("SOUL.md").exists());

    // Suggested automations from template were created.
    let snap = svc.snapshot();
    assert_eq!(snap.bots.len(), 1);
    assert!(!snap.automations.is_empty());

    // Session create / select / delete. A thread may pick a different agent
    // than the bot's; without one it inherits the bot's agent.
    assert_eq!(bot.sessions[0].agent, bot.agent);
    let s2 = svc
        .session_create(&bot.id, Some("PR #42".to_string()), Some(BotAgent::Claude))
        .unwrap();
    assert_eq!(s2.agent, BotAgent::Claude);
    let after_select = svc.session_select(&bot.id, &bot.sessions[0].id).unwrap();
    assert_eq!(
        after_select.active_session_id.as_deref(),
        Some(bot.sessions[0].id.as_str())
    );
    let after_conv = svc
        .session_update_conversation(&bot.id, &bot.sessions[0].id, "conv-uuid-1234")
        .unwrap();
    assert_eq!(after_conv.sessions[0].session_id, "conv-uuid-1234");
    assert_eq!(after_conv.sessions[0].id, bot.sessions[0].id);

    // Empty conversationId must be rejected so a live thread's UUID is never wiped (P0-2).
    assert!(svc
        .session_update_conversation(&bot.id, &bot.sessions[0].id, "")
        .is_err());
    assert_eq!(
        svc.snapshot().bots[0].sessions[0].session_id,
        "conv-uuid-1234"
    );
    // Selecting by either slot id or updated conversation id succeeds.
    let after_select_conv = svc.session_select(&bot.id, "conv-uuid-1234").unwrap();
    assert_eq!(
        after_select_conv.active_session_id.as_deref(),
        Some(bot.sessions[0].id.as_str())
    );
    let after_del = svc.session_delete(&bot.id, &s2.id).unwrap();
    assert_eq!(after_del.sessions.len(), 1);

    // Delete bot + files
    svc.delete_bot(&bot.id, true).unwrap();
    assert!(!Path::new(&bot.home_path).exists());
    assert!(svc.snapshot().bots.is_empty());
    assert!(svc.snapshot().automations.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn session_update_conversation_rejects_empty_and_preserves_existing_id() {
    let dir = temp_dir("session-conv-guard");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Preserver".to_string(),
            ..Default::default()
        })
        .unwrap();
    let sess = bot.sessions[0].clone();
    let uuid = "8e74119c-3a07-4b1c-9caf-c55e8b24c309";
    svc.session_update_conversation(&bot.id, &sess.id, uuid)
        .unwrap();

    // Empty and whitespace-only updates must fail and leave persisted UUID intact.
    assert!(svc.session_update_conversation(&bot.id, &sess.id, "").is_err());
    assert!(svc
        .session_update_conversation(&bot.id, &sess.id, "   ")
        .is_err());

    let snap = svc.snapshot();
    let saved = &snap.bots[0].sessions[0];
    assert_eq!(saved.session_id, uuid);

    // Reload from disk to confirm registry.json was not wiped.
    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    assert_eq!(reloaded.snapshot().bots[0].sessions[0].session_id, uuid);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn session_title_auto_never_overrides_an_explicit_name() {
    let dir = temp_dir("session-title");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Namer".to_string(),
            ..Default::default()
        })
        .unwrap();
    let main_sess = bot.sessions[0].clone();
    assert_eq!(main_sess.title, "Main");
    assert_eq!(main_sess.title_auto, Some(false));
    assert_eq!(bot.main_session_id.as_deref(), Some(main_sess.id.as_str()));

    // Main thread ignores automatic agent renames so its identity stays pinned.
    let main_after_auto = svc
        .session_update_title(&bot.id, &main_sess.id, "Auto rename attempt", true)
        .unwrap();
    assert_eq!(main_after_auto.sessions[0].title, "Main");

    // Normal unnamed chat threads start with `title_auto: None` and accept auto naming.
    let sess = svc.session_create(&bot.id, None, None).unwrap();
    assert_eq!(sess.title, "Thread 2");
    assert_eq!(sess.title_auto, None);

    // The agent naming a thread replaces the placeholder.
    let after_auto = svc
        .session_update_title(&bot.id, &sess.id, "Fix sidebar ordering", true)
        .unwrap();
    let auto_row = after_auto.sessions.iter().find(|s| s.id == sess.id).unwrap();
    assert_eq!(auto_row.title, "Fix sidebar ordering");
    assert_eq!(auto_row.title_auto, Some(true));
    // Naming is not activity: the newest-first sidebar order must not move.
    assert_eq!(auto_row.updated_at, sess.updated_at);

    // Re-reporting the same name is a no-op, not a write.
    let again = svc
        .session_update_title(&bot.id, &sess.id, "Fix sidebar ordering", true)
        .unwrap();
    assert_eq!(
        again.sessions.iter().find(|s| s.id == sess.id).unwrap().title,
        "Fix sidebar ordering"
    );

    // An explicit name wins and locks out later agent titles.
    let renamed = svc
        .session_update_title(&bot.id, &sess.id, "My own name", false)
        .unwrap();
    assert_eq!(
        renamed.sessions.iter().find(|s| s.id == sess.id).unwrap().title_auto,
        Some(false)
    );
    let after_agent = svc
        .session_update_title(&bot.id, &sess.id, "Agent title", true)
        .unwrap();
    let locked_row = after_agent.sessions.iter().find(|s| s.id == sess.id).unwrap();
    assert_eq!(locked_row.title, "My own name");
    assert_eq!(locked_row.title_auto, Some(false));

    // A thread created with a title is already named explicitly.
    let explicit = svc
        .session_create(&bot.id, Some("PR #42".to_string()), None)
        .unwrap();
    assert_eq!(explicit.title, "PR #42");
    assert_eq!(explicit.title_auto, Some(false));
    let unnamed = svc.session_create(&bot.id, None, None).unwrap();
    assert_eq!(unnamed.title, "Thread 4");
    assert_eq!(unnamed.title_auto, None);

    // Empty titles are rejected.
    assert!(svc
        .session_update_title(&bot.id, &sess.id, "   ", true)
        .is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn create_bot_from_template_writes_starter_skills_and_disables_suggested_automations_by_default()
{
    let dir = temp_dir("template-starter-skills");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    let bot = svc
        .create_bot(BotCreateInput {
            name: "PR Reviewer".to_string(),
            template_id: Some("pr-reviewer".to_string()),
            ..Default::default()
        })
        .unwrap();

    let skill_file = Path::new(&bot.home_path)
        .join("skills")
        .join("pr-review-checklist")
        .join("SKILL.md");
    assert!(
        skill_file.is_file(),
        "expected starter skill to be materialized at {}",
        skill_file.display()
    );
    let content = std::fs::read_to_string(&skill_file).unwrap();
    assert!(content.contains("name: pr-review-checklist"));

    // Decision 5-A: suggested automations default to disabled (`default_enabled = false`)
    // so newly created bots never burn tokens unexpectedly.
    let autos = svc.list_automations_for_bot(&bot.id);
    assert!(!autos.is_empty());
    for auto in &autos {
        assert!(
            !auto.enabled,
            "suggested automation '{}' should default to enabled=false",
            auto.title
        );
        assert!(
            auto.next_run_at.is_none(),
            "disabled suggested automation '{}' should not have next_run_at scheduled",
            auto.title
        );
    }

    // Preamble surfaces the materialized starter skill.
    let preamble = svc.preamble_for_bot(&bot.id, false).unwrap();
    assert!(preamble.contains("## Bot Starter & Local Skills"));
    assert!(preamble.contains("skills/pr-review-checklist/SKILL.md"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn http_dispatch_routes_and_isolation() {
    let dir = temp_dir("http");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    let bot1 = svc
        .create_bot(BotCreateInput {
            name: "Alpha".to_string(),
            create_suggested_automations: Some(false),
            ..Default::default()
        })
        .unwrap();
    let bot2 = svc
        .create_bot(BotCreateInput {
            name: "Beta".to_string(),
            create_suggested_automations: Some(false),
            ..Default::default()
        })
        .unwrap();

    // Missing header -> 400
    let (code, _) = http::dispatch(&svc, "GET", "/v1/bots/profile", "", &HashMap::new(), b"");
    assert_eq!(code, 400);

    let mut h1 = HashMap::new();
    h1.insert("X-MT-Bot-Id".to_string(), bot1.id.clone());
    h1.insert("X-MT-Bot-Session-Id".to_string(), "sess_1".to_string());

    let mut h2 = HashMap::new();
    h2.insert("x-mt-bot-id".to_string(), bot2.id.clone());

    // GET /v1/bots/profile
    let (code, body) = http::dispatch(&svc, "GET", "/v1/bots/profile", "", &h1, b"");
    assert_eq!(code, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["bot"]["id"], bot1.id);

    // Wrong method -> 405
    let (code, _) = http::dispatch(&svc, "POST", "/v1/bots/profile", "", &h1, b"{}");
    assert_eq!(code, 405);

    // POST /v1/bots/memory/append + /note + GET /memory
    let (code, _) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/memory/append",
        "",
        &h1,
        br#"{"text":"Remember lock_or_recover"}"#,
    );
    assert_eq!(code, 200);
    let (code, _) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/memory/note",
        "",
        &h1,
        br#"{"name":"2026-04-01.md","content":"Daily log"}"#,
    );
    assert_eq!(code, 200);
    let (code, body) = http::dispatch(&svc, "GET", "/v1/bots/memory", "", &h1, b"");
    assert_eq!(code, 200);
    assert!(body.contains("Remember lock_or_recover"));
    assert!(body.contains("2026-04-01.md"));

    // POST /v1/bots/items/ask -> creates NeedsYou item
    let (code, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items/ask",
        "",
        &h1,
        br#"{"title":"Merge PR?","prompt":"Should I merge PR #7?","options":["Yes","No"]}"#,
    );
    assert_eq!(code, 201);
    let v: Value = serde_json::from_str(&body).unwrap();
    let item_id = v["item"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["item"]["status"], "needs_you");
    assert_eq!(svc.snapshot().needs_you_count, 1);

    // Bot 2 cannot update Bot 1's item -> 404
    let update_body = format!(r#"{{"id":"{item_id}","status":"done"}}"#);
    let (code, _) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items/update",
        "",
        &h2,
        update_body.as_bytes(),
    );
    assert_eq!(code, 404);

    // Filter items by status
    let (code, body) =
        http::dispatch(&svc, "GET", "/v1/bots/items", "status=needs_you", &h1, b"");
    assert_eq!(code, 200);
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["items"].as_array().unwrap().len(), 1);

    // Answer item transitions to working and clears needs_you_count
    let answered = svc.answer_item(&item_id, "Yes, merge it", false, Vec::new()).unwrap();
    assert_eq!(answered.status, BotItemStatus::Working);
    assert_eq!(answered.owner_answer.as_deref(), Some("Yes, merge it"));
    assert_eq!(svc.snapshot().needs_you_count, 0);

    // Automations CRUD via HTTP
    let (code, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/automations",
        "",
        &h1,
        br#"{"title":"Check CI","prompt":"Inspect CI","scheduleKind":"interval","scheduleExpr":"30m"}"#,
    );
    assert_eq!(code, 201);
    let v: Value = serde_json::from_str(&body).unwrap();
    let auto_id = v["automation"]["id"].as_str().unwrap().to_string();

    let (code, _) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/automations/update",
        "",
        &h1,
        format!(r#"{{"id":"{auto_id}","enabled":false}}"#).as_bytes(),
    );
    assert_eq!(code, 200);

    let (code, _) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/automations/delete",
        "",
        &h1,
        format!(r#"{{"id":"{auto_id}"}}"#).as_bytes(),
    );
    assert_eq!(code, 200);

    // Direct item creation with question defaults to needs_you
    let q_item = svc
        .create_item(BotItemCreateInput {
            bot_id: bot1.id.clone(),
            title: "Need input".to_string(),
            question: Some(BotItemQuestion {
                prompt: "Pick A or B".to_string(),
                options: vec!["A".to_string(), "B".to_string()],
            }),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(q_item.status, BotItemStatus::NeedsYou);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_bot_handoff_creates_item_persists_and_serves_http() {
    let dir = temp_dir("handoff");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot_a = svc
        .create_bot(BotCreateInput {
            name: "Reviewer".to_string(),
            role: Some("Code review".to_string()),
            agent: Some(BotAgent::Codex),
            ..Default::default()
        })
        .unwrap();
    let bot_b = svc
        .create_bot(BotCreateInput {
            name: "Maintainer".to_string(),
            role: Some("Repo maintenance".to_string()),
            agent: Some(BotAgent::Pi),
            ..Default::default()
        })
        .unwrap();

    // Preamble for bot_a includes peer roster mentioning Maintainer.
    let preamble = svc.preamble_for_bot(&bot_a.id, false).unwrap();
    assert!(preamble.contains("Maintainer"));
    assert!(preamble.contains("handoff --to"));

    // HTTP roster & handoff endpoints.
    let mut headers = HashMap::new();
    headers.insert("x-mt-bot-id".to_string(), bot_a.id.clone());
    let (code, body) = http::dispatch(&svc, "GET", "/v1/bots/roster", "", &headers, b"");
    assert_eq!(code, 200);
    assert!(body.contains(&bot_b.id));
    assert!(!body.contains(&bot_a.id));

    let payload = serde_json::json!({
        "toBot": "Maintainer",
        "kind": "handoff",
        "title": "Fix flaky build script",
        "message": "Please inspect scripts/package.mjs",
        "priority": "high"
    });
    let (code, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/handoff",
        "",
        &headers,
        payload.to_string().as_bytes(),
    );
    assert_eq!(code, 201, "body={body}");

    let snap = svc.snapshot();
    assert_eq!(snap.handoffs.len(), 1);
    assert_eq!(snap.handoffs[0].from_bot_id, bot_a.id);
    assert_eq!(snap.handoffs[0].to_bot_id, bot_b.id);
    assert_eq!(snap.items.len(), 1);
    assert_eq!(snap.items[0].bot_id, bot_b.id);
    assert_eq!(snap.items[0].source_bot_id.as_deref(), Some(bot_a.id.as_str()));
    assert_eq!(snap.items[0].source_bot_name.as_deref(), Some("Reviewer"));

    // Reload from disk verifies handoffs.json persistence.
    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    assert_eq!(reloaded.snapshot().handoffs.len(), 1);

    // Query inbox on bot_b.
    let mut h_b = HashMap::new();
    h_b.insert("x-mt-bot-id".to_string(), bot_b.id.clone());
    let (code, body) = http::dispatch(&svc, "GET", "/v1/bots/handoffs", "direction=inbox", &h_b, b"");
    assert_eq!(code, 200);
    assert!(body.contains("Fix flaky build script"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bot_lifecycle_mounts_updates_preamble_and_safely_unmounts_on_delete() {
    let dir = temp_dir("skills-lifecycle");
    let repo_a = dir.join("repo-a");
    let repo_b = dir.join("repo-b");
    let skill_a = repo_a.join(".agents").join("skills").join("audit-skill");
    let skill_b = repo_b.join(".pi").join("skills").join("bench-skill");
    std::fs::create_dir_all(&skill_a).unwrap();
    std::fs::create_dir_all(&skill_b).unwrap();
    std::fs::write(skill_a.join("SKILL.md"), "---\nname: audit-skill\n---\n# Audit\n").unwrap();
    std::fs::write(skill_b.join("SKILL.md"), "---\nname: bench-skill\n---\n# Bench\n").unwrap();

    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    // 1. Create bot with repo_a linked -> skill_a mounted automatically.
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Skills Bot".to_string(),
            create_suggested_automations: Some(false),
            linked_projects: Some(vec![types::BotLinkedProject {
                project_id: "pa".to_string(),
                name: "Repo A".to_string(),
                path: repo_a.to_string_lossy().into_owned(),
            }]),
            ..Default::default()
        })
        .unwrap();

    let home = PathBuf::from(&bot.home_path);
    assert!(home.join(".agents/skills/audit-skill/SKILL.md").is_file());
    assert!(home.join(".claude/skills/audit-skill/SKILL.md").is_file());

    // Preamble informs the bot about the mounted skills.
    let preamble = svc.preamble_for_bot(&bot.id, false).unwrap();
    assert!(preamble.contains("## Mounted Project Skills"));
    assert!(preamble.contains("`.agents/skills/audit-skill/SKILL.md`"));

    // 2. Update linked_projects -> switch from repo_a to repo_b.
    svc.update_bot(BotUpdateInput {
        id: bot.id.clone(),
        linked_projects: Some(vec![types::BotLinkedProject {
            project_id: "pb".to_string(),
            name: "Repo B".to_string(),
            path: repo_b.to_string_lossy().into_owned(),
        }]),
        ..Default::default()
    })
    .unwrap();

    assert!(!home.join(".agents/skills/audit-skill").exists());
    assert!(home.join(".agents/skills/bench-skill/SKILL.md").is_file());
    // Source repo_a must remain intact after unlinking!
    assert!(skill_a.join("SKILL.md").is_file());

    // 3. Manual resync works cleanly.
    let report = svc.sync_bot_skills(&bot.id).unwrap();
    assert_eq!(report.unchanged, 1);
    assert_eq!(svc.mounted_skills_for_bot(&bot.id).unwrap().len(), 1);

    // 4. Delete bot + files -> bot home deleted, BOTH source repos completely intact!
    svc.delete_bot(&bot.id, true).unwrap();
    assert!(!home.exists());
    assert!(skill_a.join("SKILL.md").is_file());
    assert!(skill_b.join("SKILL.md").is_file());
    assert!(std::fs::read_to_string(skill_b.join("SKILL.md"))
        .unwrap()
        .contains("# Bench"));

    let _ = skills_mount::safe_remove_dir_all_no_follow(&dir);
}

#[test]
fn service_mutations_preserve_future_records_and_unknown_fields() {
    let dir = temp_dir("service-forward-compat");
    let bots_dir = dir.join("bots");
    std::fs::create_dir_all(&bots_dir).unwrap();

    let existing_home = bots_dir.join("alpha");
    std::fs::create_dir_all(&existing_home).unwrap();

    let future_bot = serde_json::json!({
        "id": "bot_future",
        "name": "Future Agent Bot",
        "folder": "future-agent-bot",
        "homePath": "/tmp/future-agent-bot",
        "role": "Future",
        "avatar": "FA",
        "accentColor": "purple",
        "status": "active",
        "agent": "future_agent",
        "permission": "acceptEdits",
        "createdAt": 1000,
        "updatedAt": 1000
    });
    std::fs::write(
        bots_dir.join("registry.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "version": 2,
            "futureRegistryMeta": "keep-me",
            "bots": [
                {
                    "id": "bot_alpha",
                    "name": "Alpha",
                    "folder": "alpha",
                    "homePath": existing_home.to_string_lossy(),
                    "role": "Lead",
                    "avatar": "AL",
                    "accentColor": "blue",
                    "status": "active",
                    "agent": "pi",
                    "permission": "acceptEdits",
                    "sessions": [{
                        "id": "bsess_alpha",
                        "botId": "bot_alpha",
                        "title": "Main",
                        "agent": "pi",
                        "sessionId": "bsess_alpha",
                        "createdAt": 1000,
                        "updatedAt": 1000,
                        "source": "chat",
                        "futureSessionTag": "pinned"
                    }],
                    "activeSessionId": "bsess_alpha",
                    "createdAt": 1000,
                    "updatedAt": 1000,
                    "lookAround": { "enabled": true, "everyHours": 4 }
                },
                future_bot
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let future_item = serde_json::json!({
        "id": "item_future",
        "botId": "bot_alpha",
        "title": "Remote item",
        "status": "queued_remote",
        "priority": "high",
        "createdAt": 1000,
        "updatedAt": 1000
    });
    std::fs::write(
        bots_dir.join("items.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "version": 1,
            "items": [future_item]
        }))
        .unwrap(),
    )
    .unwrap();

    let future_auto = serde_json::json!({
        "id": "auto_future",
        "botId": "bot_alpha",
        "title": "Look around",
        "prompt": "Patrol",
        "kind": "look_around",
        "enabled": true,
        "scheduleKind": "interval",
        "scheduleExpr": "4h",
        "createdAt": 1000,
        "updatedAt": 1000
    });
    let future_run = serde_json::json!({
        "id": "run_future",
        "automationId": "auto_future",
        "botId": "bot_alpha",
        "trigger": "webhook",
        "status": "completed",
        "startedAt": 1000
    });
    std::fs::write(
        bots_dir.join("automations.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "version": 1,
            "automations": [future_auto],
            "runs": [future_run]
        }))
        .unwrap(),
    )
    .unwrap();

    let future_handoff = serde_json::json!({
        "id": "ho_future",
        "fromBotId": "bot_alpha",
        "fromBotName": "Alpha",
        "toBotId": "grp_1",
        "toBotName": "Team",
        "kind": "broadcast",
        "title": "Team update",
        "message": "Heads up",
        "priority": "normal",
        "createdAt": 1000
    });
    std::fs::write(
        bots_dir.join("handoffs.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "version": 1,
            "handoffs": [future_handoff]
        }))
        .unwrap(),
    )
    .unwrap();

    // Boot BotsService and mutate every store so all 4 files are re-saved.
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let beta = svc
        .create_bot(BotCreateInput {
            name: "Beta".into(),
            create_suggested_automations: Some(false),
            ..Default::default()
        })
        .unwrap();
    svc.create_item(BotItemCreateInput {
        bot_id: beta.id.clone(),
        title: "Normal item".into(),
        ..Default::default()
    })
    .unwrap();
    svc.create_automation(BotAutomationCreateInput {
        bot_id: beta.id.clone(),
        title: "Normal auto".into(),
        prompt: "Run check".into(),
        kind: None,
        schedule_kind: types::BotScheduleKind::Interval,
        schedule_expr: "1h".into(),
        enabled: Some(true),
    })
    .unwrap();
    svc.create_handoff(BotHandoffCreateInput {
        from_bot_id: "bot_alpha".into(),
        to_bot: beta.id.clone(),
        kind: Some(BotHandoffKind::Handoff),
        title: "Check".into(),
        message: "Please check".into(),
        priority: Some(BotItemPriority::Normal),
    })
    .unwrap();

    // Verify all 4 files retained future records, unknown fields, and future metadata.
    let reg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(bots_dir.join("registry.json")).unwrap())
            .unwrap();
    assert_eq!(reg["version"], 2);
    assert_eq!(reg["futureRegistryMeta"], "keep-me");
    let reg_bots = reg["bots"].as_array().unwrap();
    assert_eq!(reg_bots.len(), 3);
    assert!(reg_bots.contains(&future_bot));
    let alpha_val = reg_bots.iter().find(|b| b["id"] == "bot_alpha").unwrap();
    assert_eq!(alpha_val["lookAround"]["everyHours"], 4);
    assert_eq!(alpha_val["sessions"][0]["futureSessionTag"], "pinned");

    let items: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(bots_dir.join("items.json")).unwrap())
            .unwrap();
    let items_arr = items["items"].as_array().unwrap();
    assert_eq!(items_arr.len(), 3); // 1 created + 1 from handoff + 1 preserved future item
    assert!(items_arr.contains(&future_item));

    let autos: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(bots_dir.join("automations.json")).unwrap(),
    )
    .unwrap();
    assert!(autos["automations"].as_array().unwrap().contains(&future_auto));
    assert!(autos["runs"].as_array().unwrap().contains(&future_run));

    let handoffs: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(bots_dir.join("handoffs.json")).unwrap())
            .unwrap();
    let handoffs_arr = handoffs["handoffs"].as_array().unwrap();
    assert_eq!(handoffs_arr.len(), 2);
    assert!(handoffs_arr.contains(&future_handoff));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn delivery_queue_idle_immediate_vs_busy_coalesce_on_turn_end() {
    use mt_host::host_spi::HostSessionState as ParentSessionState;
    use std::cell::RefCell;

    let dir = temp_dir("delivery-coalesce");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    let bot = svc
        .create_bot(BotCreateInput {
            name: "Queue Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let sess = svc
        .session_create(&bot.id, Some("Main".to_string()), None)
        .unwrap();
    let sid = sess.session_id.clone();

    let idle_state = || ParentSessionState::RpcIdle {
        tab_id: "tab-1".to_string(),
        agent: "pi".to_string(),
    };
    let busy_state = || ParentSessionState::RpcBusy {
        tab_id: "tab-1".to_string(),
        agent: "pi".to_string(),
    };

    let sent: RefCell<Vec<(String, String)>> = RefCell::new(Vec::new());
    let is_busy = RefCell::new(false);
    let probe = |_: &str| {
        if *is_busy.borrow() {
            busy_state()
        } else {
            idle_state()
        }
    };

    // 1. Idle session: sends immediately and marks optimistic_busy.
    let dispatched = svc.deliver_or_queue_with(
        &bot.id,
        &sid,
        BotDeliveryKind::ItemAnswer,
        Some("item-1".to_string()),
        "first answer".to_string(),
        false,
        probe,
        |tab_id, _agent, prompt| {
            sent.borrow_mut().push((tab_id.to_string(), prompt.to_string()));
            Ok(())
        },
    );
    assert!(dispatched);
    assert_eq!(sent.borrow().len(), 1);
    assert_eq!(sent.borrow()[0].1, "first answer");

    // 2. Immediate second delivery before on_turn_end: optimistic_busy queues it
    //    even if runtime state still reports RpcIdle.
    let dispatched2 = svc.deliver_or_queue_with(
        &bot.id,
        &sid,
        BotDeliveryKind::ItemAnswer,
        Some("item-2".to_string()),
        "second answer".to_string(),
        false,
        probe,
        |tab_id, _agent, prompt| {
            sent.borrow_mut().push((tab_id.to_string(), prompt.to_string()));
            Ok(())
        },
    );
    assert!(!dispatched2);

    // 3. Third delivery while RpcBusy: also queued.
    *is_busy.borrow_mut() = true;
    let dispatched3 = svc.deliver_or_queue_with(
        &bot.id,
        &sid,
        BotDeliveryKind::Handoff,
        Some("item-3".to_string()),
        "handoff payload".to_string(),
        false,
        probe,
        |tab_id, _agent, prompt| {
            sent.borrow_mut().push((tab_id.to_string(), prompt.to_string()));
            Ok(())
        },
    );
    assert!(!dispatched3);
    assert_eq!(sent.borrow().len(), 1);
    assert_eq!(svc.snapshot().queued_deliveries.len(), 2);

    // 4. Reload from disk verifies runtime_state.json persisted both queued entries.
    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    assert_eq!(reloaded.snapshot().queued_deliveries.len(), 2);

    // 5. Turn ends -> idle -> coalesces both queued messages into ONE prompt.
    *is_busy.borrow_mut() = false;
    let drained = svc.on_session_turn_end_with(&sid, probe, |tab_id, _agent, prompt| {
        sent.borrow_mut().push((tab_id.to_string(), prompt.to_string()));
        Ok(())
    });
    assert_eq!(drained, 2);
    assert_eq!(sent.borrow().len(), 2);
    let coalesced = &sent.borrow()[1].1;
    assert!(coalesced.contains("[2 updates arrived while you were busy]"));
    assert!(coalesced.contains("second answer"));
    assert!(coalesced.contains("handoff payload"));
    assert!(svc.snapshot().queued_deliveries.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn held_answers_stage_release_and_clear() {
    use mt_host::host_spi::HostSessionState as ParentSessionState;
    use std::cell::RefCell;

    let dir = temp_dir("held-answers");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    let bot = svc
        .create_bot(BotCreateInput {
            name: "Hold Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let sess = svc.session_create(&bot.id, None, None).unwrap();
    let sid = sess.session_id.clone();

    let idle_probe = |_: &str| ParentSessionState::RpcIdle {
        tab_id: "tab-h".to_string(),
        agent: "pi".to_string(),
    };
    let busy_probe = |_: &str| ParentSessionState::RpcBusy {
        tab_id: "tab-h".to_string(),
        agent: "pi".to_string(),
    };

    let sent: RefCell<Vec<String>> = RefCell::new(Vec::new());

    // Queue two held answers even though session is idle -> neither dispatches.
    let d1 = svc.deliver_or_queue_with(
        &bot.id,
        &sid,
        BotDeliveryKind::ItemAnswer,
        Some("item-a".to_string()),
        "held 1".to_string(),
        true,
        idle_probe,
        |_, _, p| {
            sent.borrow_mut().push(p.to_string());
            Ok(())
        },
    );
    let d2 = svc.deliver_or_queue_with(
        &bot.id,
        &sid,
        BotDeliveryKind::ItemAnswer,
        Some("item-b".to_string()),
        "held 2".to_string(),
        true,
        idle_probe,
        |_, _, p| {
            sent.borrow_mut().push(p.to_string());
            Ok(())
        },
    );
    assert!(!d1 && !d2);
    assert!(sent.borrow().is_empty());

    // Turn end must NOT flush held items.
    let drained = svc.on_session_turn_end_with(&sid, idle_probe, |_, _, p| {
        sent.borrow_mut().push(p.to_string());
        Ok(())
    });
    assert_eq!(drained, 0);
    assert!(sent.borrow().is_empty());
    assert_eq!(svc.snapshot().queued_deliveries.len(), 2);

    // Release held answers -> flips held_by_owner=false and coalesces into 1 dispatch.
    let released = svc
        .release_held_answers_with(&bot.id, idle_probe, |_, _, p| {
            sent.borrow_mut().push(p.to_string());
            Ok(())
        })
        .unwrap();
    assert_eq!(released, 2);
    assert_eq!(sent.borrow().len(), 1);
    assert!(sent.borrow()[0].contains("[2 updates arrived while you were busy]"));
    assert!(sent.borrow()[0].contains("held 1"));
    assert!(sent.borrow()[0].contains("held 2"));
    assert!(svc.snapshot().queued_deliveries.is_empty());

    // Stage another held + one non-held (while busy), then clear_held_answers.
    svc.deliver_or_queue_with(
        &bot.id,
        &sid,
        BotDeliveryKind::ItemAnswer,
        Some("item-c".to_string()),
        "keep-non-held".to_string(),
        false,
        busy_probe,
        |_, _, _| Ok(()),
    );
    svc.deliver_or_queue_with(
        &bot.id,
        &sid,
        BotDeliveryKind::ItemAnswer,
        Some("item-d".to_string()),
        "drop-held".to_string(),
        true,
        busy_probe,
        |_, _, _| Ok(()),
    );
    let cleared = svc.clear_held_answers(&bot.id).unwrap();
    assert_eq!(cleared, 1);
    let remaining = svc.snapshot().queued_deliveries;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].prompt, "keep-non-held");
    assert!(!remaining[0].held_by_owner);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn usage_limit_wait_lifecycle_auto_resume_and_exhaustion() {
    use crate::usage_limit::{DetectedUsageLimit, MAX_AUTO_RESUME_ATTEMPTS};
    use mt_host::host_spi::HostSessionState as ParentSessionState;
    use std::cell::RefCell;

    let dir = temp_dir("usage-limit-svc");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    let bot = svc
        .create_bot(BotCreateInput {
            name: "Limit Bot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let sess = svc.session_create(&bot.id, None, None).unwrap();
    let sid = sess.session_id.clone();

    let idle_probe = |_: &str| ParentSessionState::RpcIdle {
        tab_id: "tab-lim".to_string(),
        agent: "claude".to_string(),
    };

    // Create one Working item and one Manual Waiting item.
    let working = svc
        .create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            title: "Working task".to_string(),
            session_id: Some(sid.clone()),
            status: Some(BotItemStatus::Working),
            ..Default::default()
        })
        .unwrap();
    let manual_wait = svc
        .create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            title: "Manual wait".to_string(),
            session_id: Some(sid.clone()),
            status: Some(BotItemStatus::Waiting),
            ..Default::default()
        })
        .unwrap();

    let base = 1_750_000_000_000_u64;
    svc.record_usage_limit_stop_at(
        &sid,
        Some(bot.id.clone()),
        DetectedUsageLimit {
            agent: BotAgent::Claude,
            reset_at: base + 60_000,
            reset_estimated: false,
            reason: "You've hit your limit".to_string(),
        },
        base,
        &[],
    );

    let snap = svc.snapshot();
    assert_eq!(snap.usage_limits.len(), 1);
    let w_item = snap.items.iter().find(|i| i.id == working.id).unwrap();
    assert_eq!(w_item.status, BotItemStatus::Waiting);
    assert_eq!(w_item.wait_kind, Some(BotItemWaitKind::UsageLimit));
    assert_eq!(w_item.resume_at, Some(base + 60_000));
    let m_item = snap.items.iter().find(|i| i.id == manual_wait.id).unwrap();
    assert_eq!(m_item.status, BotItemStatus::Waiting);
    assert_eq!(m_item.wait_kind, None);

    // Queued delivery while limited stays queued even when session is RpcIdle.
    let dispatched = svc.deliver_or_queue_with(
        &bot.id,
        &sid,
        BotDeliveryKind::ItemAnswer,
        Some(working.id.clone()),
        "queued during limit".to_string(),
        false,
        idle_probe,
        |_, _, _| panic!("must not dispatch while usage-limited"),
    );
    assert!(!dispatched);

    // Before due time, scheduler tick dispatches nothing.
    let resumed: RefCell<Vec<String>> = RefCell::new(Vec::new());
    svc.process_due_usage_limit_resumes_with(
        base + 30_000,
        &[],
        idle_probe,
        |tab_id, _, prompt| {
            resumed.borrow_mut().push(format!("{tab_id}:{prompt}"));
            Ok(())
        },
        |_, _| panic!("no worker expected"),
    );
    assert!(resumed.borrow().is_empty());

    // After due time (+jitter), simulate MAX_AUTO_RESUME_ATTEMPTS failing/re-hitting limit.
    let mut cursor = base + 120_000;
    for attempt in 1..=MAX_AUTO_RESUME_ATTEMPTS {
        let before = resumed.borrow().len();
        svc.process_due_usage_limit_resumes_with(
            cursor,
            &[],
            idle_probe,
            |tab_id, _, prompt| {
                resumed.borrow_mut().push(format!("{tab_id}:{prompt}"));
                Ok(())
            },
            |_, _| panic!("no worker expected"),
        );
        assert_eq!(
            resumed.borrow().len(),
            before + 1,
            "attempt {attempt} should dispatch resume prompt"
        );
        // Advance past exponential backoff for the next attempt.
        cursor += 20 * 60_000;
    }
    assert_eq!(resumed.borrow().len(), MAX_AUTO_RESUME_ATTEMPTS as usize);

    // When the 3rd attempt hits the provider limit again, stop is exhausted ->
    // item escalates to NeedsYou, and Manual wait remains untouched.
    svc.record_usage_limit_stop_at(
        &sid,
        Some(bot.id.clone()),
        DetectedUsageLimit {
            agent: BotAgent::Claude,
            reset_at: cursor + 60_000,
            reset_estimated: false,
            reason: "You've hit your limit again".to_string(),
        },
        cursor,
        &[],
    );
    // Further scheduler ticks must not dispatch past MAX_AUTO_RESUME_ATTEMPTS.
    svc.process_due_usage_limit_resumes_with(
        cursor + 120_000,
        &[],
        idle_probe,
        |_, _, _| panic!("must not dispatch after MAX_AUTO_RESUME_ATTEMPTS"),
        |_, _| panic!("no worker expected"),
    );

    let snap_after = svc.snapshot();
    let escalated = snap_after.items.iter().find(|i| i.id == working.id).unwrap();
    assert_eq!(escalated.status, BotItemStatus::NeedsYou);
    assert!(escalated.question.is_some());
    let m_after = snap_after
        .items
        .iter()
        .find(|i| i.id == manual_wait.id)
        .unwrap();
    assert_eq!(m_after.status, BotItemStatus::Waiting);
    assert_eq!(m_after.wait_kind, None);

    // Clearing the exhausted stop, then disabling auto_resume_on_limit suppresses ticks,
    // and clearing restores Waiting(UsageLimit) back to Working.
    assert!(svc.clear_usage_limit_stop_at(&sid, cursor + 130_000, &[]));
    svc.update_bot(BotUpdateInput {
        id: bot.id.clone(),
        auto_resume_on_limit: Some(false),
        ..Default::default()
    })
    .unwrap();
    svc.update_item(BotItemUpdateInput {
        id: working.id.clone(),
        status: Some(BotItemStatus::Working),
        ..Default::default()
    })
    .unwrap();
    svc.record_usage_limit_stop_at(
        &sid,
        Some(bot.id.clone()),
        DetectedUsageLimit {
            agent: BotAgent::Codex,
            reset_at: base + 10_000,
            reset_estimated: false,
            reason: "rate_limit".to_string(),
        },
        base,
        &[],
    );
    assert_eq!(
        svc.snapshot()
            .items
            .iter()
            .find(|i| i.id == working.id)
            .unwrap()
            .wait_kind,
        Some(BotItemWaitKind::UsageLimit)
    );
    svc.process_due_usage_limit_resumes_with(
        base + 120_000,
        &[],
        idle_probe,
        |_, _, _| panic!("auto_resume_on_limit=false must not auto-resume"),
        |_, _| panic!("no worker expected"),
    );

    assert!(svc.clear_usage_limit_stop_at(&sid, base + 130_000, &[]));
    let restored = svc
        .snapshot()
        .items
        .into_iter()
        .find(|i| i.id == working.id)
        .unwrap();
    assert_eq!(restored.status, BotItemStatus::Working);
    assert_eq!(restored.wait_kind, None);
    assert_eq!(restored.resume_at, None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn item_links_idempotent_unlink_and_cross_bot_isolation() {
    let dir = temp_dir("item-links");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot_a = svc
        .create_bot(BotCreateInput {
            name: "Link Bot A".into(),
            ..Default::default()
        })
        .unwrap();
    let bot_b = svc
        .create_bot(BotCreateInput {
            name: "Link Bot B".into(),
            ..Default::default()
        })
        .unwrap();
    let item = svc
        .create_item(BotItemCreateInput {
            bot_id: bot_a.id.clone(),
            session_id: None,
            title: "Track PR and worker".into(),
            description: None,
            status: Some(BotItemStatus::Working),
            priority: None,
            question: None,
            artifacts: None,
            kind: Some(BotItemKind::Suggestion),
            attachments: None,
        })
        .unwrap();
    assert_eq!(item.kind, BotItemKind::Suggestion);
    assert!(item.links.is_empty());

    // Link PR via HTTP with URL auto-population.
    let pr_url = "https://github.com/acme/repo/pull/42";
    let mut h_a = HashMap::new();
    h_a.insert("X-MT-Bot-Id".to_string(), bot_a.id.clone());
    let mut h_b = HashMap::new();
    h_b.insert("X-MT-Bot-Id".to_string(), bot_b.id.clone());

    let (status, raw) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items/link",
        "",
        &h_a,
        serde_json::json!({
            "itemId": item.id,
            "kind": "pull_request",
            "ref": pr_url,
            "label": "PR #42"
        })
        .to_string()
        .as_bytes(),
    );
    let body: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(status, 200, "body={body}");
    assert_eq!(body["item"]["links"].as_array().unwrap().len(), 1);
    assert_eq!(body["item"]["links"][0]["url"], pr_url);

    // Idempotent re-link updates label without creating duplicate.
    let (status, raw) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items/link",
        "",
        &h_a,
        serde_json::json!({
            "itemId": item.id,
            "kind": "pull_request",
            "ref": pr_url,
            "label": "PR #42 updated"
        })
        .to_string()
        .as_bytes(),
    );
    let body: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(status, 200);
    assert_eq!(body["item"]["links"].as_array().unwrap().len(), 1);
    assert_eq!(body["item"]["links"][0]["label"], "PR #42 updated");

    // Worker helper links idempotently and cross-bot ownership is enforced.
    svc.link_worker_to_item(&bot_a.id, &item.id, "wrk_1", Some("Build worker"))
        .unwrap();
    assert!(svc.validate_item_belongs_to_bot(&bot_a.id, &item.id).is_ok());
    assert!(svc.validate_item_belongs_to_bot(&bot_b.id, &item.id).is_err());

    // Cross-bot HTTP link & unlink must be rejected with 403.
    let (status, _) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items/link",
        "",
        &h_b,
        serde_json::json!({
            "itemId": item.id,
            "kind": "worktree",
            "ref": r"C:\wt\bad"
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(status, 403);

    let (status, _) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items/unlink",
        "",
        &h_b,
        serde_json::json!({
            "itemId": item.id,
            "kind": "worker",
            "ref": "wrk_1"
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(status, 403);

    // Owner bot unlinks worker, leaving only the PR link.
    let (status, raw) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items/unlink",
        "",
        &h_a,
        serde_json::json!({
            "itemId": item.id,
            "kind": "worker",
            "ref": "wrk_1"
        })
        .to_string()
        .as_bytes(),
    );
    let body: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(status, 200);
    assert_eq!(body["item"]["links"].as_array().unwrap().len(), 1);
    assert_eq!(body["item"]["links"][0]["kind"], "pull_request");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn item_attachments_validation_classification_and_answer_delivery() {
    let dir = temp_dir("item-attachments");
    let files_dir = dir.join("my attachments");
    std::fs::create_dir_all(&files_dir).unwrap();
    let img_path = files_dir.join("screen.png");
    let txt_path = files_dir.join("notes with space.txt");
    std::fs::write(&img_path, b"fake-png-bytes").unwrap();
    std::fs::write(&txt_path, b"hello attachment").unwrap();

    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Attach Bot".into(),
            ..Default::default()
        })
        .unwrap();
    let sess = svc.session_create(&bot.id, None, None).unwrap();
    let sid = sess.session_id.clone();

    let item = svc
        .create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            session_id: Some(sid.clone()),
            title: "Review screenshot".into(),
            description: None,
            status: Some(BotItemStatus::Working),
            priority: None,
            question: None,
            artifacts: None,
            kind: None,
            attachments: None,
        })
        .unwrap();

    // Update via HTTP with mixed image + file attachments.
    let mut h = HashMap::new();
    h.insert("X-MT-Bot-Id".to_string(), bot.id.clone());
    let (status, raw) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items/ask",
        "",
        &h,
        serde_json::json!({
            "id": item.id,
            "prompt": "Looks right?",
            "attachments": [
                img_path.to_string_lossy().to_string(),
                txt_path.to_string_lossy().to_string()
            ]
        })
        .to_string()
        .as_bytes(),
    );
    let body: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(status, 200, "body={body}");
    let last_upd = body["item"]["updates"].as_array().unwrap().last().unwrap();
    let atts = last_upd["attachments"].as_array().unwrap();
    assert_eq!(atts.len(), 2);
    assert_eq!(atts[0]["kind"], "image");
    assert_eq!(atts[1]["kind"], "file");

    // Reject relative paths, missing files, > 8 files, and > 10MB files.
    assert!(resolve_item_attachments(&[BotItemAttachmentInput::Path("rel.txt".into())]).is_err());
    let missing = files_dir.join("does-not-exist.txt");
    assert!(resolve_item_attachments(&[BotItemAttachmentInput::Path(
        missing.to_string_lossy().to_string()
    )])
    .is_err());
    let too_many: Vec<_> = (0..9)
        .map(|_| BotItemAttachmentInput::Path(txt_path.to_string_lossy().to_string()))
        .collect();
    assert!(resolve_item_attachments(&too_many).is_err());

    let oversized = files_dir.join("huge.bin");
    let f = std::fs::File::create(&oversized).unwrap();
    f.set_len(MAX_ITEM_ATTACHMENT_BYTES + 1).unwrap();
    drop(f);
    assert!(resolve_item_attachments(&[BotItemAttachmentInput::Path(
        oversized.to_string_lossy().to_string()
    )])
    .is_err());

    // Owner answers with attachments -> wake prompt embeds both image note and quoted @path.
    let att_inputs = vec![
        BotItemAttachmentInput::Path(img_path.to_string_lossy().to_string()),
        BotItemAttachmentInput::Path(txt_path.to_string_lossy().to_string()),
    ];
    let resolved_atts = resolve_item_attachments(&att_inputs).unwrap();
    let answered = svc
        .answer_item(&item.id, "Ship it", true, att_inputs)
        .unwrap();
    assert_eq!(answered.updates.last().unwrap().attachments.len(), 2);

    let delivered = std::sync::Mutex::new(Vec::<String>::new());
    let sent = svc.deliver_or_queue_with_attachments(
        &bot.id,
        &sid,
        BotDeliveryKind::ItemAnswer,
        Some(item.id.clone()),
        "Ship it".to_string(),
        resolved_atts,
        false,
        |_| mt_host::host_spi::HostSessionState::RpcIdle {
            tab_id: "tab-att".to_string(),
            agent: "pi".to_string(),
        },
        |_, _, prompt| {
            delivered.lock().unwrap().push(prompt.to_string());
            Ok(())
        },
    );
    assert!(sent);
    let prompts = delivered.lock().unwrap();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("[Image attachment: screen.png]"));
    assert!(prompts[0].contains(&format!("@\"{}\"", txt_path.to_string_lossy())));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn http_readonly_and_memory_only_policy_403_enforcement() {
    let dir = temp_dir("http-policy-403");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "GuardBot".to_string(),
            ..Default::default()
        })
        .unwrap();
    let run_sid = "run-policy-session-1".to_string();
    let mut h = HashMap::new();
    h.insert("X-MT-Bot-Id".to_string(), bot.id.clone());
    h.insert("X-MT-Bot-Session-Id".to_string(), run_sid.clone());

    // Layer 1 ReadOnly guard: GET profile + POST suggestions allowed; write routes + /v1/orch/* denied (403).
    let guard = svc
        .policy_registry
        .register_guard(
            run_sid.clone(),
            bot.id.clone(),
            look_around::ExecutionPolicy::ReadOnly,
            now_ms(),
        )
        .unwrap();

    let (status, _) = http::dispatch(&svc, "GET", "/v1/bots/profile", "", &h, b"");
    assert_eq!(status, 200);

    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items",
        "",
        &h,
        br#"{"title":"Should be blocked"}"#,
    );
    assert_eq!(status, 403, "body={body}");

    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/memory/append",
        "",
        &h,
        br#"{"text":"blocked"}"#,
    );
    assert_eq!(status, 403, "body={body}");

    assert!(svc
        .policy_registry
        .check_http_route(Some(&run_sid), "GET", "/v1/orch/tasks")
        .is_err());
    assert!(svc
        .policy_registry
        .check_http_route(Some(&run_sid), "POST", "/v1/orch/spawn")
        .is_err());

    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/suggestions",
        "",
        &h,
        br#"{"title":"Review open PR #12","rationale":"CI failed on main"}"#,
    );
    assert_eq!(status, 201, "body={body}");

    // Dropping PolicyGuard automatically lifts the restriction.
    drop(guard);
    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items",
        "",
        &h,
        br#"{"title":"Allowed after guard drop"}"#,
    );
    assert_eq!(status, 201, "body={body}");

    // Layer 1 MemoryOnly guard (Tidy-up): memory routes allowed, items & suggestions blocked (403).
    let _mem_guard = svc
        .policy_registry
        .register_guard(
            run_sid.clone(),
            bot.id.clone(),
            look_around::ExecutionPolicy::MemoryOnly,
            now_ms(),
        )
        .unwrap();

    let (status, _) = http::dispatch(&svc, "GET", "/v1/bots/memory", "", &h, b"");
    assert_eq!(status, 200);

    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/memory/append",
        "",
        &h,
        br#"{"text":"Consolidated memory bullet"}"#,
    );
    assert_eq!(status, 200, "body={body}");

    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/suggestions",
        "",
        &h,
        br#"{"title":"Blocked in MemoryOnly"}"#,
    );
    assert_eq!(status, 403, "body={body}");

    let (status, body) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/items",
        "",
        &h,
        br#"{"title":"Blocked in MemoryOnly"}"#,
    );
    assert_eq!(status, 403, "body={body}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn http_suggestions_dedup_start_dismiss_and_auto_arm() {
    let dir = temp_dir("suggestions-dedup");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Scout".to_string(),
            ..Default::default()
        })
        .unwrap();
    assert!(bot.look_around.armed_at.is_none());

    // Completing the bot's first conversation auto-arms Look around.
    let sid = bot.active_session_id.clone().unwrap();
    svc.on_session_turn_end_with(
        &sid,
        |_| mt_host::host_spi::HostSessionState::RpcIdle {
            tab_id: "tab-arm".to_string(),
            agent: "pi".to_string(),
        },
        |_, _, _| Ok(()),
    );
    let armed_bot = svc
        .snapshot()
        .bots
        .into_iter()
        .find(|b| b.id == bot.id)
        .unwrap();
    assert!(armed_bot.look_around.armed_at.is_some());

    // Update Look around schedule via service API.
    let updated = svc
        .update_look_around(BotLookAroundUpdateInput {
            bot_id: bot.id.clone(),
            enabled: Some(true),
            every_hours: Some(2),
            start_hour: Some(9),
            end_hour: Some(18),
            weekdays_only: Some(false),
        })
        .unwrap();
    assert!(updated.look_around.enabled);
    assert_eq!(updated.look_around.every_hours, 2);
    assert!(!updated.look_around.weekdays_only);

    // POST /v1/bots/suggestions twice with equivalent titles -> deduplicated.
    let mut h = HashMap::new();
    h.insert("X-MT-Bot-Id".to_string(), bot.id.clone());
    let (st1, raw1) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/suggestions",
        "",
        &h,
        br#"{"title":"Fix flaky auth test!","rationale":"Failed 2x today","priority":"high"}"#,
    );
    assert_eq!(st1, 201, "raw1={raw1}");
    let v1: Value = serde_json::from_str(&raw1).unwrap();
    assert_eq!(v1["status"], "added");
    let sug_id = v1["suggestion"]["id"].as_str().unwrap().to_string();

    let (st2, raw2) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/suggestions",
        "",
        &h,
        br#"{"title":"  fix flaky auth test  ","rationale":"duplicate"}"#,
    );
    assert_eq!(st2, 200, "raw2={raw2}");
    let v2: Value = serde_json::from_str(&raw2).unwrap();
    assert_eq!(v2["status"], "duplicate");
    assert_eq!(v2["existingId"], sug_id);

    // Snapshot exposes open suggestions.
    let snap = svc.snapshot();
    assert_eq!(snap.suggestions.len(), 1);
    assert_eq!(snap.suggestions[0].id, sug_id);

    // Start suggestion -> promotes to Working BotItem and marks suggestion Started.
    let started = svc.start_suggestion(&bot.id, &sug_id).unwrap();
    assert_eq!(started.suggestion.status, look_around::BotSuggestionStatus::Started);
    assert_eq!(started.item.status, BotItemStatus::Working);
    assert_eq!(started.suggestion.started_item_id.as_deref(), Some(started.item.id.as_str()));

    // Dismiss a second suggestion.
    let (st3, raw3) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/suggestions",
        "",
        &h,
        br#"{"title":"Prune stale branch","rationale":"Merged last week"}"#,
    );
    assert_eq!(st3, 201);
    let v3: Value = serde_json::from_str(&raw3).unwrap();
    let sug2_id = v3["suggestion"]["id"].as_str().unwrap().to_string();
    let dismissed = svc.dismiss_suggestion(&bot.id, &sug2_id).unwrap();
    assert_eq!(dismissed.status, look_around::BotSuggestionStatus::Dismissed);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn takeover_links_project_mounts_skills_and_creates_working_item() {
    let dir = temp_dir("takeover");
    let project_dir = dir.join("sample-repo");
    let skill_dir = project_dir.join(".claude").join("skills").join("triage");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: triage\ndescription: Triage issues\n---\nCheck logs first.\n",
    )
    .unwrap();

    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Responder".to_string(),
            ..Default::default()
        })
        .unwrap();
    let original_session_id = bot.active_session_id.clone().unwrap();

    let res = svc
        .takeover(BotTakeoverInput {
            bot_id: bot.id.clone(),
            project_path: project_dir.to_string_lossy().to_string(),
            project_name: Some("Sample Repo".to_string()),
            goal: "Investigate memory spike on startup".to_string(),
            source_tab_id: Some("tab-orig-99".to_string()),
            create_new_session: Some(true),
        })
        .unwrap();

    assert_eq!(res.bot.linked_projects.len(), 1);
    assert_eq!(res.bot.linked_projects[0].name, "Sample Repo");
    assert_eq!(res.item.status, BotItemStatus::Working);
    assert!(res.item.description.contains("Investigate memory spike on startup"));
    assert!(res.item.description.contains("tab-orig-99"));
    assert_ne!(res.session.session_id, original_session_id);
    assert_eq!(
        res.bot.active_session_id.as_deref(),
        Some(res.session.session_id.as_str())
    );

    // Mounted project skill must be visible in bot's skills directory.
    let mounted_skill = Path::new(&res.bot.home_path)
        .join(".claude")
        .join("skills")
        .join("triage")
        .join("SKILL.md");
    assert!(mounted_skill.exists(), "expected mounted skill at {}", mounted_skill.display());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn transcript_write_paginated_read_continue_in_chat_and_policy_guard_lifecycle() {
    use mt_host::execution_policy::SessionExecutionPolicy;
    use crate::transcript::{BotRunTranscriptLine, TranscriptWriter};
    use std::sync::Mutex as StdMutex;

    struct RecordingLookAroundRunner {
        registry: StdMutex<Option<Arc<look_around::ActivePolicyRegistry>>>,
        observed_policy: StdMutex<Option<SessionExecutionPolicy>>,
        observed_sid: StdMutex<Option<String>>,
    }

    impl AutomationRunner for RecordingLookAroundRunner {
        fn execute(
            &self,
            req: AutomationExecRequest,
        ) -> Result<AutomationExecResult, String> {
            let reg = self.registry.lock().unwrap().clone().unwrap();
            let active = reg.session_execution_policy(&req.run_session_id);
            *self.observed_policy.lock().unwrap() = Some(active);
            *self.observed_sid.lock().unwrap() = Some(req.run_session_id.clone());

            let mut writer =
                TranscriptWriter::open(Path::new(&req.bot.home_path), &req.run_id)?;
            writer.append(&BotRunTranscriptLine::Prompt {
                ts: 1000,
                text: req.prompt.clone(),
            });
            writer.append(&BotRunTranscriptLine::ToolCall {
                ts: 1001,
                tool: "Bash".to_string(),
                input: Some("git status".to_string()),
            });
            writer.append(&BotRunTranscriptLine::PolicyDenied {
                ts: 1002,
                tool: "Edit".to_string(),
                reason: "Read-only patrol".to_string(),
            });
            writer.append(&BotRunTranscriptLine::Assistant {
                ts: 1003,
                text: "Found 1 stale PR needing attention.".to_string(),
            });
            writer.append(&BotRunTranscriptLine::Usage {
                ts: 1004,
                input_tokens: 120,
                output_tokens: 45,
                cache_tokens: 0,
                cost_usd: Some(0.002),
            });

            Ok(AutomationExecResult {
                reply_text: "Found 1 stale PR needing attention.".to_string(),
                session_id: Some(req.run_session_id),
                activity: vec!["Bash: git status".to_string()],
                has_transcript: true,
            })
        }
    }

    let dir = temp_dir("transcript-lookaround");
    let runner = Arc::new(RecordingLookAroundRunner {
        registry: StdMutex::new(None),
        observed_policy: StdMutex::new(None),
        observed_sid: StdMutex::new(None),
    });
    let svc = BotsService::new_for_test(dir.clone(), runner.clone());
    *runner.registry.lock().unwrap() = Some(svc.policy_registry.clone());
    let bot = svc
        .create_bot(BotCreateInput {
            name: "PatrolBot".to_string(),
            ..Default::default()
        })
        .unwrap();

    let (run, dispatch) =
        scheduler::prepare_manual_look_around(&svc, &bot.id, now_ms()).unwrap();
    let run_id = run.id.clone();
    scheduler::execute_and_record_with_policy(&svc, dispatch, retry::RetryPolicy::default());

    // PolicyGuard was active as ReadOnly during execution and unregistered after exit.
    assert_eq!(
        *runner.observed_policy.lock().unwrap(),
        Some(SessionExecutionPolicy::ReadOnly)
    );
    let run_sid = runner.observed_sid.lock().unwrap().clone().unwrap();
    assert_eq!(
        svc.policy_registry.session_execution_policy(&run_sid),
        SessionExecutionPolicy::Full
    );

    // Run record reflects kind=look_around and has_transcript=true.
    let snap = svc.snapshot();
    let finished_run = snap.runs.iter().find(|r| r.id == run_id).unwrap();
    assert_eq!(finished_run.kind.as_deref(), Some("look_around"));
    assert!(finished_run.has_transcript);

    // Paginated transcript readback.
    let page1 = svc.read_run_transcript(&bot.id, &run_id, 0, 2).unwrap();
    assert_eq!(page1.total, 5);
    assert_eq!(page1.lines.len(), 2);
    let page2 = svc.read_run_transcript(&bot.id, &run_id, 2, 10).unwrap();
    assert_eq!(page2.total, 5);
    assert_eq!(page2.lines.len(), 3);
    assert!(matches!(page2.lines[0], BotRunTranscriptLine::PolicyDenied { .. }));

    // Continue in Chat seeds a fresh session with run summary + follow-up prompt.
    let continued = svc
        .continue_run_in_chat(&bot.id, &run_id, Some("Open a draft fix for it".to_string()))
        .unwrap();
    assert!(continued.initial_prompt.contains("Found 1 stale PR needing attention."));
    assert!(continued.initial_prompt.contains("Open a draft fix for it"));

    // Orphan JSONL pruning removes unreferenced files without touching live run transcript.
    let orphan_path = Path::new(&bot.home_path).join("runs").join("run-orphan-old.jsonl");
    std::fs::write(&orphan_path, "{\"kind\":\"assistant\",\"ts\":1,\"text\":\"stale\"}\n").unwrap();
    let keep: std::collections::HashSet<String> = [run_id.clone()].into_iter().collect();
    let removed = transcript::prune_orphan_transcripts(Path::new(&bot.home_path), &keep);
    assert_eq!(removed, 1);
    assert!(!orphan_path.exists());
    assert!(transcript::has_transcript(Path::new(&bot.home_path), &run_id));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mcp_tools_crud_dpapi_secret_isolation_and_http_propose() {
    let dir = temp_dir("mcp-tools");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "ToolBot".to_string(),
            ..Default::default()
        })
        .unwrap();

    let secret_val = "Bearer ultra-secret-mcp-token-987654";
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("Authorization".to_string(), secret_val.to_string());

    let summary = svc
        .tools_upsert(BotMcpServerUpsertInput {
            bot_id: bot.id.clone(),
            name: "linear".to_string(),
            transport: mcp_tools::BotMcpTransport::Http,
            url: Some("https://mcp.linear.app/mcp".to_string()),
            command: None,
            args: None,
            enabled: Some(true),
            headers: Some(headers),
            env: None,
            replace_secrets: None,
            remove_secret_keys: None,
        })
        .unwrap();
    assert_eq!(summary.name, "linear");
    assert!(summary.has_credentials);
    assert_eq!(summary.header_names, vec!["Authorization".to_string()]);

    // Plaintext secret MUST NEVER appear in tools.json or in summary JSON or HTTP GET /v1/bots/tools.
    let tools_json_raw =
        std::fs::read_to_string(Path::new(&bot.home_path).join(mcp_tools::BOT_TOOLS_FILE))
            .unwrap();
    assert!(!tools_json_raw.contains(secret_val));

    let listed = svc.tools_list(&bot.id).unwrap();
    assert_eq!(listed.len(), 1);
    let listed_json = serde_json::to_string(&listed).unwrap();
    assert!(!listed_json.contains(secret_val));

    let mut h = HashMap::new();
    h.insert("X-MT-Bot-Id".to_string(), bot.id.clone());
    let (st_list, raw_list) = http::dispatch(&svc, "GET", "/v1/bots/tools", "", &h, b"");
    assert_eq!(st_list, 200);
    assert!(!raw_list.contains(secret_val));

    // In-memory resolution decrypts via DPAPI, and Claude/Pi injection builders work cleanly.
    let (resolved, warnings) =
        mcp_tools::resolve_enabled_servers(&dir, &bot.id, Path::new(&bot.home_path));
    assert!(warnings.is_empty(), "warnings={warnings:?}");
    assert_eq!(resolved.len(), 1);
    assert_eq!(
        resolved[0].headers.get("Authorization").map(String::as_str),
        Some(secret_val)
    );
    let claude_tmp =
        mcp_tools::write_claude_runtime_mcp_file(&dir, &bot.id, &resolved).unwrap().unwrap();
    assert!(claude_tmp.exists());
    let _ = std::fs::remove_file(&claude_tmp);
    let pi_env = mcp_tools::build_pi_mcp_env_payload(&resolved).unwrap().unwrap();
    assert!(pi_env.contains("\"linear\""));

    // HTTP `POST /v1/bots/tools/propose` creates a `needs_you` approval item and NEVER writes tools.json.
    let (st_prop, raw_prop) = http::dispatch(
        &svc,
        "POST",
        "/v1/bots/tools/propose",
        "",
        &h,
        br#"{"name":"sentry","url":"https://mcp.sentry.io/mcp","reason":"Inspect error spikes"}"#,
    );
    assert_eq!(st_prop, 201, "raw_prop={raw_prop}");
    let prop_body: Value = serde_json::from_str(&raw_prop).unwrap();
    assert_eq!(prop_body["item"]["status"], "needs_you");
    assert_eq!(svc.tools_list(&bot.id).unwrap().len(), 1);

    // Delete server -> removes config and purges DPAPI secret.
    svc.tools_delete(&bot.id, "linear").unwrap();
    assert!(svc.tools_list(&bot.id).unwrap().is_empty());
    let cred_id = summary.credential_id.as_deref().unwrap();
    assert!(secrets_dpapi::list_secret_keys(&dir, &bot.id, cred_id)
        .unwrap()
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn home_fs_and_terminal_sessions_roundtrip() {
    let dir = temp_dir("home-fs-terms");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "HomeBot".to_string(),
            ..Default::default()
        })
        .unwrap();

    svc.home_write(&bot.id, "notes/plan.md", "# Plan\nShip Phase 2+3\n")
        .unwrap();
    let read = svc.home_read(&bot.id, "notes/plan.md").unwrap();
    assert_eq!(read.content.as_deref(), Some("# Plan\nShip Phase 2+3\n"));
    assert!(!read.binary);

    let entries = svc.home_list(&bot.id, Some("notes")).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "plan.md");

    svc.home_delete(&bot.id, "notes/plan.md").unwrap();
    assert!(svc.home_read(&bot.id, "notes/plan.md").is_err());

    // Terminal sessions update deduplicates and persists.
    let updated = svc
        .update_terminal_sessions(
            &bot.id,
            vec![
                "term-1".to_string(),
                " ".to_string(),
                "term-2".to_string(),
                "term-1".to_string(),
            ],
        )
        .unwrap();
    assert_eq!(updated.terminal_session_ids, vec!["term-1", "term-2"]);

    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let persisted = reloaded
        .snapshot()
        .bots
        .into_iter()
        .find(|b| b.id == bot.id)
        .unwrap();
    assert_eq!(persisted.terminal_session_ids, vec!["term-1", "term-2"]);

    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------- Phase 4 + Phase 5 Integration Tests

#[test]
fn phase4_archive_secret_scan_blocks_and_clean_roundtrip() {
    let dir = temp_dir("p4-archive-rt");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    let fake_pat = format!("{}_{}", "ghp", "1234567890abcdefghijklmnopqrstuvwxyzABCD");
    let bot = svc
        .create_bot(BotCreateInput {
            name: "PackBot".to_string(),
            role: Some("Release Engineer".to_string()),
            soul_markdown: Some(format!("# PackBot\nLeaked token: {fake_pat}\n")),
            memory_markdown: Some("# Memory\nKeep releases green.\n".to_string()),
            create_suggested_automations: Some(false),
            ..Default::default()
        })
        .unwrap();
    svc.write_memory_note(&bot.id, "checklist.md", "- Verify build\n", false)
        .unwrap();
    // Add a skill under <bot_home>/skills/release-check/SKILL.md.
    svc.home_write(
        &bot.id,
        "skills/release-check/SKILL.md",
        "# Release Check\nRun cargo test.\n",
    )
    .unwrap();
    // Add an enabled automation (export+import must force it to enabled = false).
    svc.create_automation(BotAutomationCreateInput {
        bot_id: bot.id.clone(),
        title: "Nightly check".to_string(),
        prompt: "Check build status".to_string(),
        kind: Some(BotAutomationKind::Standard),
        schedule_kind: BotScheduleKind::Interval,
        schedule_expr: "60m".to_string(),
        enabled: Some(true),
    })
    .unwrap();
    // Add one HTTP MCP server (with secret header) and one Stdio MCP server.
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("Authorization".to_string(), "Bearer super-secret-value".to_string());
    svc.tools_upsert(BotMcpServerUpsertInput {
        bot_id: bot.id.clone(),
        name: "linear".to_string(),
        transport: mcp_tools::BotMcpTransport::Http,
        url: Some("https://mcp.linear.app/mcp".to_string()),
        command: None,
        args: None,
        enabled: Some(true),
        headers: Some(headers),
        env: None,
        replace_secrets: None,
        remove_secret_keys: None,
    })
    .unwrap();
    svc.tools_upsert(BotMcpServerUpsertInput {
        bot_id: bot.id.clone(),
        name: "local_cli".to_string(),
        transport: mcp_tools::BotMcpTransport::Stdio,
        url: None,
        command: Some("node".to_string()),
        args: Some(vec!["server.mjs".to_string()]),
        enabled: Some(true),
        headers: None,
        env: None,
        replace_secrets: None,
        remove_secret_keys: None,
    })
    .unwrap();

    // 1. Scan detects the leaked token, redacts preview, and lists skipped stdio tool.
    let scan_dirty = svc.archive_scan(&bot.id, true).unwrap();
    assert!(!scan_dirty.clean);
    assert!(!scan_dirty.findings.is_empty());
    assert!(!scan_dirty.findings[0].preview.contains(&fake_pat));
    assert_eq!(scan_dirty.skipped_stdio_tools, vec!["local_cli"]);

    // 2. Export is blocked and does NOT write any file on disk.
    let zip_path = dir.join("packbot.mtbot.zip");
    let blocked = svc
        .archive_export(&bot.id, &zip_path.to_string_lossy(), true, None)
        .unwrap();
    assert!(!blocked.exported);
    assert!(blocked.dest_path.is_none());
    assert!(!blocked.findings.is_empty());
    assert!(!zip_path.exists());

    // 3. Redact SOUL.md -> scan is clean -> export succeeds.
    svc.write_profile(&bot.id, "SOUL.md", "# PackBot\nClean instructions.\n")
        .unwrap();
    let scan_clean = svc.archive_scan(&bot.id, true).unwrap();
    assert!(scan_clean.clean);
    assert!(scan_clean.findings.is_empty());

    let exported = svc
        .archive_export(
            &bot.id,
            &zip_path.to_string_lossy(),
            true,
            Some("Configure Linear API key after import.".to_string()),
        )
        .unwrap();
    assert!(exported.exported);
    assert!(zip_path.is_file());
    assert_eq!(exported.skipped_stdio_tools, vec!["local_cli"]);

    // 4. Inspect validates archive and summarizes manifest + security warnings.
    let inspected = svc.archive_inspect(&zip_path.to_string_lossy()).unwrap();
    assert_eq!(inspected.manifest.name, "PackBot");
    assert_eq!(inspected.skills, vec!["release-check"]);
    assert_eq!(inspected.tools.len(), 1);
    assert_eq!(inspected.tools[0].name, "linear");
    assert_eq!(inspected.tools[0].header_names, vec!["Authorization"]);
    assert_eq!(inspected.schedules.len(), 1);
    assert!(!inspected.schedules[0].enabled);
    assert!(inspected.has_memory);
    assert!(!inspected.warnings.is_empty());

    // 5. Import creates a new bot with skills, memory, disabled schedules, and NO auto-imported tools/secrets.
    let imported = svc
        .archive_import(
            &zip_path.to_string_lossy(),
            Some("PackBot Clone".to_string()),
            true,
        )
        .unwrap();
    assert_eq!(imported.bot.name, "PackBot Clone");
    assert_eq!(imported.imported_skills, vec!["release-check"]);
    assert!(imported
        .imported_memory_files
        .contains(&"MEMORY.md".to_string()));
    assert!(imported
        .imported_memory_files
        .contains(&"memory/checklist.md".to_string()));
    assert_eq!(imported.imported_automations.len(), 1);
    assert!(
        !imported.imported_automations[0].enabled,
        "imported schedules must unconditionally start disabled"
    );
    assert_eq!(imported.tools_requiring_confirmation.len(), 1);
    assert_eq!(imported.tools_requiring_confirmation[0].name, "linear");
    // No tools or stdio commands were auto-configured on the imported bot.
    assert!(svc.tools_list(&imported.bot.id).unwrap().is_empty());
    // Skill file materialized on disk.
    let skill_read = svc
        .home_read(&imported.bot.id, "skills/release-check/SKILL.md")
        .unwrap();
    assert!(skill_read
        .content
        .as_deref()
        .unwrap_or("")
        .contains("Run cargo test"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn phase4_external_import_openclaw_and_hermes_sets_origin_and_skips_denylist() {
    let dir = temp_dir("p4-ext-import");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));

    // Fake OpenClaw bot workspace with both allowlisted and denylisted entries.
    let oc_dir = dir.join("fake-openclaw-agent");
    std::fs::create_dir_all(oc_dir.join("memory")).unwrap();
    std::fs::create_dir_all(oc_dir.join("skills/bug-triage")).unwrap();
    std::fs::create_dir_all(oc_dir.join("sessions")).unwrap();
    std::fs::write(
        oc_dir.join("IDENTITY.md"),
        "# Identity\n- Name: ClawOps\n- Role: Incident Responder\n",
    )
    .unwrap();
    std::fs::write(oc_dir.join("SOUL.md"), "# Soul\nStay calm during incidents.\n").unwrap();
    std::fs::write(oc_dir.join("MEMORY.md"), "# Memory\nPager rota notes.\n").unwrap();
    std::fs::write(oc_dir.join("memory/ops.md"), "Restart worker before DB.\n").unwrap();
    std::fs::write(
        oc_dir.join("skills/bug-triage/SKILL.md"),
        "# Bug Triage\nCollect stack traces.\n",
    )
    .unwrap();
    std::fs::write(oc_dir.join(".env"), "OPENAI_API_KEY=sk-secret-must-never-import\n").unwrap();
    std::fs::write(oc_dir.join("credentials.json"), r#"{"token":"secret-cred"}"#).unwrap();
    std::fs::write(oc_dir.join("sessions/chat.sqlite"), "binary-db").unwrap();

    let oc_res = svc
        .import_external_bot(
            import_sources::ExternalBotApp::OpenClaw,
            &oc_dir.to_string_lossy(),
            None,
        )
        .unwrap();
    assert_eq!(oc_res.bot.name, "ClawOps");
    assert_eq!(oc_res.origin.app, import_sources::ExternalBotApp::OpenClaw);
    assert_eq!(oc_res.bot.imported_from.as_ref(), Some(&oc_res.origin));
    assert!(oc_res.imported_memory);
    assert_eq!(oc_res.imported_skills, vec!["bug-triage"]);
    assert!(oc_res
        .skipped_entries
        .iter()
        .any(|s| s.relative_path == ".env"));
    assert!(oc_res
        .skipped_entries
        .iter()
        .any(|s| s.relative_path == "credentials.json"));
    let oc_profile = svc.read_profile(&oc_res.bot.id).unwrap();
    assert!(oc_profile.soul.contains("Stay calm during incidents."));
    assert!(!oc_profile.soul.contains("sk-secret-must-never-import"));
    assert!(oc_profile.memory.contains("Pager rota notes."));
    assert_eq!(oc_profile.memory_notes.len(), 1);
    assert!(!Path::new(&oc_res.bot.home_path).join(".env").exists());

    // Fake Hermes profile directory.
    let hermes_dir = dir.join("fake-hermes-home");
    std::fs::create_dir_all(hermes_dir.join("skills/docs")).unwrap();
    std::fs::write(hermes_dir.join("SOUL.md"), "# Hermes\nKeep docs crisp.\n").unwrap();
    std::fs::write(hermes_dir.join("config.yaml"), "api_key: super-secret\n").unwrap();
    std::fs::write(
        hermes_dir.join("skills/docs/SKILL.md"),
        "# Docs\nUpdate changelog.\n",
    )
    .unwrap();

    let hermes_res = svc
        .import_external_bot(
            import_sources::ExternalBotApp::Hermes,
            &hermes_dir.to_string_lossy(),
            Some("Hermes Docs".to_string()),
        )
        .unwrap();
    assert_eq!(hermes_res.bot.name, "Hermes Docs");
    assert_eq!(hermes_res.origin.app, import_sources::ExternalBotApp::Hermes);
    assert_eq!(hermes_res.bot.imported_from.as_ref(), Some(&hermes_res.origin));
    assert_eq!(hermes_res.imported_skills, vec!["docs"]);
    assert!(hermes_res
        .skipped_entries
        .iter()
        .any(|s| s.relative_path == "config.yaml"));

    // Persistence across reload preserves imported_from provenance.
    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let reloaded_oc = reloaded.get_bot(&oc_res.bot.id).unwrap();
    assert_eq!(reloaded_oc.imported_from.as_ref(), Some(&oc_res.origin));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bots_skills_full_lifecycle_upsert_toggle_copy_delete_and_sync() {
    let dir = temp_dir("skills-full-lifecycle");
    let user_home = dir.join("user-home");
    let proj_dir = dir.join("proj-a");
    std::fs::create_dir_all(user_home.join(".agents").join("skills").join("global-helper"))
        .unwrap();
    std::fs::write(
        user_home
            .join(".agents")
            .join("skills")
            .join("global-helper")
            .join("SKILL.md"),
        "---\nname: Global Helper\ndescription: Read-only global helper\n---\n# Global\n",
    )
    .unwrap();
    std::fs::create_dir_all(proj_dir.join(".agents").join("skills").join("repo-lint")).unwrap();
    std::fs::write(
        proj_dir
            .join(".agents")
            .join("skills")
            .join("repo-lint")
            .join("SKILL.md"),
        "# Repo Lint\n\nProject linter.\n",
    )
    .unwrap();

    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "SkillsBot".to_string(),
            linked_projects: Some(vec![BotLinkedProject {
                project_id: "p1".to_string(),
                name: "RepoA".to_string(),
                path: proj_dir.to_string_lossy().into_owned(),
            }]),
            ..Default::default()
        })
        .unwrap();

    let created = svc
        .skills_upsert(super::skills_manage::BotSkillUpsertInput {
            bot_id: bot.id.clone(),
            slug: "custom-skill".to_string(),
            markdown: "---\nname: Custom Skill\ndescription: Owned by bot\n---\n# Custom\n"
                .to_string(),
            enabled: Some(true),
        })
        .unwrap();
    assert_eq!(created.key, "bot:custom-skill");
    assert!(created.mounted);
    assert!(Path::new(&bot.home_path)
        .join(".agents")
        .join("skills")
        .join("custom-skill")
        .join("SKILL.md")
        .is_file());
    assert!(Path::new(&bot.home_path)
        .join(".claude")
        .join("skills")
        .join("custom-skill")
        .join("SKILL.md")
        .is_file());

    let content = svc
        .skills_read_with_user_home(
            &bot.id,
            Some(&user_home),
            super::skills_manage::BotSkillScope::Bot,
            "custom-skill",
            None,
        )
        .unwrap();
    assert!(!content.readonly);
    assert!(content.markdown.contains("Owned by bot"));

    // Toggle off bot skill and persist across reload.
    let after_toggle = svc
        .skills_toggle_with_user_home(&bot.id, Some(&user_home), "bot:custom-skill", false)
        .unwrap();
    let toggled = after_toggle
        .iter()
        .find(|s| s.key == "bot:custom-skill")
        .unwrap();
    assert!(!toggled.enabled);
    assert!(!toggled.mounted);
    assert!(!Path::new(&bot.home_path)
        .join(".agents")
        .join("skills")
        .join("custom-skill")
        .exists());

    let reloaded = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    assert_eq!(
        reloaded.get_bot(&bot.id).unwrap().disabled_skills,
        vec!["bot:custom-skill".to_string()]
    );

    // Copy global skill into bot.
    let global_path = user_home
        .join(".agents")
        .join("skills")
        .join("global-helper")
        .to_string_lossy()
        .into_owned();
    let copied = reloaded
        .skills_copy_to_bot_with_user_home(
            super::skills_manage::BotSkillCopyInput {
                bot_id: bot.id.clone(),
                source_scope: super::skills_manage::BotSkillScope::Global,
                source_slug: "global-helper".to_string(),
                source_path: global_path,
                target_slug: Some("copied-helper".to_string()),
            },
            Some(&user_home),
        )
        .unwrap();
    assert_eq!(copied.slug, "copied-helper");
    assert!(copied.mounted);

    let sync_res = reloaded.skills_sync(&bot.id).unwrap();
    assert_eq!(sync_res.bot_count, 1);
    assert_eq!(sync_res.project_count, 1);
    assert_eq!(sync_res.mounted_count, 2);

    reloaded.skills_delete(&bot.id, "custom-skill").unwrap();
    assert!(reloaded
        .get_bot(&bot.id)
        .unwrap()
        .disabled_skills
        .is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tools_upsert_merges_and_deletes_individual_secret_keys_safely() {
    use std::collections::BTreeMap;

    let dir = temp_dir("mcp-secret-merge");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "McpBot".to_string(),
            ..Default::default()
        })
        .unwrap();

    let mut init_headers = BTreeMap::new();
    init_headers.insert("Authorization".to_string(), "Bearer tok-1".to_string());
    init_headers.insert("X-Custom".to_string(), "custom-1".to_string());

    let s1 = svc
        .tools_upsert(BotMcpServerUpsertInput {
            bot_id: bot.id.clone(),
            name: "linear".to_string(),
            transport: BotMcpTransport::Http,
            url: Some("https://mcp.linear.app/mcp".to_string()),
            command: None,
            args: Some(Vec::new()),
            enabled: Some(true),
            headers: Some(init_headers),
            env: None,
            replace_secrets: None,
            remove_secret_keys: None,
        })
        .unwrap();
    assert_eq!(
        s1.header_names,
        vec!["Authorization".to_string(), "X-Custom".to_string()]
    );

    // Editing server metadata with headers: None & replace_secrets: None MUST preserve existing secrets.
    let s2 = svc
        .tools_upsert(BotMcpServerUpsertInput {
            bot_id: bot.id.clone(),
            name: "linear".to_string(),
            transport: BotMcpTransport::Http,
            url: Some("https://mcp.linear.app/v2/mcp".to_string()),
            command: None,
            args: Some(Vec::new()),
            enabled: Some(true),
            headers: None,
            env: None,
            replace_secrets: None,
            remove_secret_keys: None,
        })
        .unwrap();
    assert_eq!(
        s2.header_names,
        vec!["Authorization".to_string(), "X-Custom".to_string()]
    );

    let file2 = super::mcp_tools::load_bot_tools(Path::new(&bot.home_path));
    let cred_id = file2.servers[0].credential_id.clone().unwrap();
    let map2 = super::secrets_dpapi::read_secret_map(&dir, &bot.id, &cred_id)
        .unwrap()
        .unwrap();
    assert_eq!(map2.get("Authorization").map(String::as_str), Some("Bearer tok-1"));
    assert_eq!(map2.get("X-Custom").map(String::as_str), Some("custom-1"));

    // Per-key merge + remove_secret_keys removes X-Custom and adds X-New while keeping Authorization.
    let mut add_headers = BTreeMap::new();
    add_headers.insert("X-New".to_string(), "new-val".to_string());
    let s3 = svc
        .tools_upsert(BotMcpServerUpsertInput {
            bot_id: bot.id.clone(),
            name: "linear".to_string(),
            transport: BotMcpTransport::Http,
            url: Some("https://mcp.linear.app/v2/mcp".to_string()),
            command: None,
            args: Some(Vec::new()),
            enabled: Some(true),
            headers: Some(add_headers),
            env: None,
            replace_secrets: Some(false),
            remove_secret_keys: Some(vec!["X-Custom".to_string()]),
        })
        .unwrap();
    assert_eq!(
        s3.header_names,
        vec!["Authorization".to_string(), "X-New".to_string()]
    );
    let map3 = super::secrets_dpapi::read_secret_map(&dir, &bot.id, &cred_id)
        .unwrap()
        .unwrap();
    assert_eq!(map3.get("Authorization").map(String::as_str), Some("Bearer tok-1"));
    assert_eq!(map3.get("X-New").map(String::as_str), Some("new-val"));
    assert!(!map3.contains_key("X-Custom"));

    // Removing all remaining keys deletes the DPAPI secret cleanly.
    let s4 = svc
        .tools_upsert(BotMcpServerUpsertInput {
            bot_id: bot.id.clone(),
            name: "linear".to_string(),
            transport: BotMcpTransport::Http,
            url: Some("https://mcp.linear.app/v2/mcp".to_string()),
            command: None,
            args: Some(Vec::new()),
            enabled: Some(true),
            headers: None,
            env: None,
            replace_secrets: Some(false),
            remove_secret_keys: Some(vec!["Authorization".to_string(), "X-New".to_string()]),
        })
        .unwrap();
    assert!(s4.header_names.is_empty());
    assert!(s4.credential_id.is_none());
    assert!(super::secrets_dpapi::read_secret_map(&dir, &bot.id, &cred_id)
        .unwrap()
        .is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn item_snooze_preserves_status_excludes_needs_you_and_sweeps_expiry() {
    let dir = temp_dir("item-snooze");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Snoozer".to_string(),
            ..Default::default()
        })
        .unwrap();

    let item = svc
        .create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            title: "Approve release".to_string(),
            description: Some("Needs confirmation".to_string()),
            status: Some(BotItemStatus::NeedsYou),
            priority: Some(BotItemPriority::High),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(svc.snapshot().needs_you_count, 1);

    let now_ms = super::now_ms();
    let future_iso = super::format_utc_iso_ms(now_ms + 3_600_000);
    let snoozed = svc
        .snooze_item(&item.id, Some(future_iso.clone()))
        .unwrap();
    assert_eq!(snoozed.status, BotItemStatus::NeedsYou);
    assert_eq!(snoozed.snoozed_until.as_deref(), Some(future_iso.as_str()));
    assert_eq!(svc.snapshot().needs_you_count, 0);

    // Past timestamps are rejected when snoozing.
    let past_iso = super::format_utc_iso_ms(now_ms.saturating_sub(60_000));
    assert!(svc.snooze_item(&item.id, Some(past_iso)).is_err());

    // Passing None unsnoozes immediately.
    let unsnoozed = svc.snooze_item(&item.id, None).unwrap();
    assert!(unsnoozed.snoozed_until.is_none());
    assert_eq!(svc.snapshot().needs_you_count, 1);

    // Re-snooze and advance clock past deadline to test automatic sweep.
    let short_iso = super::format_utc_iso_ms(now_ms + 10_000);
    svc.snooze_item(&item.id, Some(short_iso)).unwrap();
    assert_eq!(svc.snapshot().needs_you_count, 0);
    let cleared = svc.sweep_expired_snoozes(now_ms + 20_000);
    assert_eq!(cleared, 1);
    let resurfaced = svc.get_item(&item.id).unwrap();
    assert!(resurfaced.snoozed_until.is_none());
    assert_eq!(resurfaced.status, BotItemStatus::NeedsYou);
    assert_eq!(svc.snapshot().needs_you_count, 1);

    // Terminal items cannot be snoozed.
    svc.update_item(BotItemUpdateInput {
        id: item.id.clone(),
        status: Some(BotItemStatus::Done),
        ..Default::default()
    })
    .unwrap();
    assert!(svc.snooze_item(&item.id, Some(future_iso)).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn run_item_marks_working_logs_request_and_rejects_closed_items() {
    let dir = temp_dir("item-run");
    let svc = BotsService::new_for_test(dir.clone(), Arc::new(NoopRunner));
    let bot = svc
        .create_bot(BotCreateInput {
            name: "Runner".to_string(),
            ..Default::default()
        })
        .unwrap();

    let item = svc
        .create_item(BotItemCreateInput {
            bot_id: bot.id.clone(),
            title: "Prune merged worktrees".to_string(),
            description: Some("Owner approval pending".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(item.status, BotItemStatus::Planned);

    let ran = svc.run_item(&item.id).unwrap();
    assert_eq!(ran.status, BotItemStatus::Working);
    let last = ran.updates.last().expect("run should log an owner update");
    assert_eq!(last.text, "Run now");
    assert_eq!(last.author, BotItemAuthor::Owner);
    assert_eq!(last.status, Some(BotItemStatus::Working));

    // Closed items cannot be re-run.
    svc.update_item(BotItemUpdateInput {
        id: item.id.clone(),
        status: Some(BotItemStatus::Done),
        ..Default::default()
    })
    .unwrap();
    assert!(svc.run_item(&item.id).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn runtime_enable_disable_controls_scheduler_http_and_hooks() {
    use mt_host::host_spi::{ChatSessionHook, HttpExtension, OrchItemHook};

    let dir = temp_dir("plugin-toggle");
    let svc = BotsService::new_internal(
        dir.clone(),
        "http://127.0.0.1:49999".to_string(),
        "test-token".to_string(),
        Arc::new(NoopRunner),
        true,
        false,
    );

    // Booting disabled does not start scheduler or allow execution.
    assert!(!svc.is_enabled());
    assert!(svc.is_shutting_down());
    assert!(svc.scheduler.lock_or_recover().is_none());

    let bot = svc
        .create_bot(BotCreateInput {
            name: "Toggle Bot".to_string(),
            create_suggested_automations: Some(false),
            ..Default::default()
        })
        .unwrap();
    let auto = svc
        .create_automation(BotAutomationCreateInput {
            bot_id: bot.id.clone(),
            title: "Ping".to_string(),
            prompt: "say hi".to_string(),
            kind: None,
            schedule_kind: BotScheduleKind::Once,
            schedule_expr: "2099-01-01T00:00:00Z".to_string(),
            enabled: Some(false),
        })
        .unwrap();

    let http_ext = BotsHttpExtension {
        svc: Arc::downgrade(&svc),
    };
    let chat_hook = BotsChatSessionHook {
        svc: Arc::downgrade(&svc),
    };
    let orch_hook = BotsOrchItemHook {
        svc: Arc::downgrade(&svc),
    };

    // While disabled: HTTP /v1/bots returns 503, policy rejects /v1/bots/* but allows /v1/orch/*,
    // hooks are no-ops, and run_automation_now returns disabled error.
    let (status, body) = http_ext
        .dispatch_http("GET", "/v1/bots/snapshot", "", &HashMap::new(), &[])
        .unwrap();
    assert_eq!(status, 503);
    assert!(body.contains("bots plugin is disabled"), "body={body}");
    assert!(http_ext
        .check_http_policy(None, "GET", "/v1/bots/snapshot")
        .is_err());
    assert!(http_ext
        .check_http_policy(None, "GET", "/v1/orch/workers")
        .is_ok());
    assert!(chat_hook.preamble_for_session(&bot.id, false).is_none());
    assert!(chat_hook.env_for_session(&bot.id, "tab1").is_empty());
    assert!(chat_hook.cleared_env_keys().is_empty());
    assert!(chat_hook.resolve_policy_home(&bot.id).is_none());
    assert!(orch_hook
        .resolve_owner_for_session(bot.active_session_id.as_deref().unwrap())
        .is_none());
    assert!(orch_hook
        .validate_item_belongs_to_owner(&bot.id, "nonexistent")
        .is_ok());
    assert!(svc.run_automation_now(&auto.id).is_err());

    // Enabling starts the scheduler and restores hooks & HTTP routes.
    svc.set_enabled(true);
    assert!(svc.is_enabled());
    assert!(!svc.is_shutting_down());
    assert!(svc.scheduler.lock_or_recover().is_some());

    let mut headers = HashMap::new();
    headers.insert("x-mt-bot-id".to_string(), bot.id.clone());
    let (status_on, _) = http_ext
        .dispatch_http("GET", "/v1/bots/profile", "", &headers, &[])
        .unwrap();
    assert_eq!(status_on, 200);
    assert!(chat_hook.preamble_for_session(&bot.id, false).is_some());
    assert!(!chat_hook.cleared_env_keys().is_empty());
    assert!(chat_hook.resolve_policy_home(&bot.id).is_some());
    assert_eq!(
        orch_hook.resolve_owner_for_session(bot.active_session_id.as_deref().unwrap()),
        Some(bot.id.clone())
    );

    // Disabling stops and joins the scheduler cleanly.
    svc.set_enabled(false);
    assert!(!svc.is_enabled());
    assert!(svc.is_shutting_down());
    assert!(svc.scheduler.lock_or_recover().is_none());
    assert!(svc.run_automation_now(&auto.id).is_err());

    let _ = std::fs::remove_dir_all(&dir);
}
