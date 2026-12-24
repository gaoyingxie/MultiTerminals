//! Loopback HTTP route dispatcher for `/v1/bots/*` backed by `mt_host::loopback_http::Router`.

use std::collections::HashMap;
use std::sync::OnceLock;

use mt_host::loopback_http::{HttpErr, Request, Response, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::look_around::{RecordSuggestionInput, RecordSuggestionResult};
use super::types::{
    BotAutomationCreateInput, BotAutomationKind, BotAutomationUpdateInput, BotHandoffCreateInput,
    BotHandoffKind, BotItemAttachmentInput, BotItemAuthor, BotItemCreateInput, BotItemKind,
    BotItemLinkInput, BotItemLinkKind, BotItemPriority, BotItemQuestion, BotItemStatus,
    BotItemUpdateInput, BotScheduleKind,
};
use super::BotsService;

static ROUTER: OnceLock<Router<BotsService>> = OnceLock::new();

fn bot_id_header(req: &Request) -> Result<&str, HttpErr> {
    req.header("x-mt-bot-id")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HttpErr::bad_request("missing X-MT-Bot-Id header"))
}

fn session_id_header(req: &Request) -> Option<String> {
    req.header("x-mt-bot-session-id")
        .or_else(|| req.header("x-mt-session-id"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn err_pair((status, msg): (u16, String)) -> HttpErr { HttpErr::new(status, msg) }

fn require_field(val: Option<String>, field: &str) -> Result<String, HttpErr> {
    val.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| HttpErr::bad_request(format!("missing required field '{field}'")))
}

fn bots_router() -> &'static Router<BotsService> {
    ROUTER.get_or_init(|| {
        Router::new()
            .before(|svc: &BotsService, req: &Request| {
                let bot_id = bot_id_header(req)?;
                let session_id = session_id_header(req);
                svc.policy_registry
                    .check_http_route(session_id.as_deref(), &req.method, &req.path)
                    .map_err(HttpErr::forbidden)?;
                svc.get_bot(bot_id)
                    .ok_or_else(|| HttpErr::not_found(format!("unknown bot: {bot_id}")))?;
                Ok(())
            })
            .get("/v1/bots/profile", |svc, req| {
                let bot_id = bot_id_header(req)?;
                let bot = svc.get_bot(bot_id)
                    .ok_or_else(|| HttpErr::not_found(format!("unknown bot: {bot_id}")))?;
                Ok(Response::ok(json!({ "ok": true, "linkedProjects": bot.linked_projects, "bot": bot })))
            })
            .get("/v1/bots/memory", |svc, req| {
                let profile = svc.read_profile(bot_id_header(req)?).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "profile": profile })))
            })
            .post("/v1/bots/memory/append", |svc, req| {
                let body: MemoryAppendBody = req.json()?;
                let text = body.text.or(body.content)
                    .ok_or_else(|| HttpErr::bad_request("missing required field 'text'"))?;
                let profile = svc.append_memory(bot_id_header(req)?, &text).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "profile": profile })))
            })
            .post("/v1/bots/memory/note", |svc, req| {
                let body: MemoryNoteBody = req.json()?;
                let name = body.name.or(body.file)
                    .ok_or_else(|| HttpErr::bad_request("missing required field 'name'"))?;
                let content = body.content.or(body.text)
                    .ok_or_else(|| HttpErr::bad_request("missing required field 'content'"))?;
                let append = body.append.unwrap_or_else(|| body.overwrite.map(|ow| !ow).unwrap_or(false));
                let profile = svc.write_memory_note(bot_id_header(req)?, &name, &content, append)
                    .map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "profile": profile })))
            })
            .get("/v1/bots/workspace", |svc, req| {
                let purposes = svc.workspace_purposes(bot_id_header(req)?).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "workspaces": purposes })))
            })
            .post("/v1/bots/workspace", |svc, req| {
                let body: WorkspaceBody = req.json()?;
                let purposes = svc.set_workspace_purpose(bot_id_header(req)?, &body.project_id, &body.text, "bot")
                    .map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "workspaces": purposes })))
            })
            .get("/v1/bots/items", |svc, req| {
                let status_filter = match req.query_param("status") {
                    Some(raw) if !raw.is_empty() => Some(
                        BotItemStatus::parse(&raw)
                            .ok_or_else(|| HttpErr::bad_request(format!("invalid status filter: '{raw}'")))?,
                    ),
                    _ => None,
                };
                Ok(Response::ok(json!({ "ok": true, "items": svc.list_items_for_bot(bot_id_header(req)?, status_filter) })))
            })
            .post("/v1/bots/items", |svc, req| {
                let body: ItemCreateBody = req.json()?;
                let item = svc.create_item(BotItemCreateInput {
                    bot_id: bot_id_header(req)?.to_string(),
                    session_id: body.session_id.or_else(|| session_id_header(req)),
                    title: body.title, description: body.description, status: body.status,
                    priority: body.priority, question: body.question, artifacts: body.artifacts,
                    kind: body.kind, attachments: body.attachments,
                }).map_err(HttpErr::bad_request)?;
                Ok(Response::created(json!({ "ok": true, "item": item })))
            })
            .post("/v1/bots/items/update", |svc, req| {
                let bot_id = bot_id_header(req)?;
                let body: ItemUpdateBody = req.json()?;
                let id = body.id.or(body.item_id).filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| HttpErr::bad_request("missing required field 'id'"))?;
                let existing = svc.get_item(&id).filter(|it| it.bot_id == bot_id)
                    .ok_or_else(|| HttpErr::not_found(format!("unknown item for bot: {id}")))?;
                let item = svc.update_item(BotItemUpdateInput {
                    id: existing.id, title: body.title, description: body.description,
                    status: body.status, priority: body.priority, question: body.question,
                    note: body.note, author: Some(body.author.unwrap_or(BotItemAuthor::Bot)),
                    artifact: body.artifact, attachments: body.attachments,
                }).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "item": item })))
            })
            .post("/v1/bots/items/ask", |svc, req| {
                let bot_id = bot_id_header(req)?;
                let body: ItemAskBody = req.json()?;
                let prompt = require_field(body.prompt.or(body.question), "prompt")?;
                let question = BotItemQuestion {
                    prompt: prompt.clone(),
                    options: body.options.unwrap_or_default().into_iter()
                        .map(|o| o.trim().to_string()).filter(|o| !o.is_empty()).collect(),
                };
                if let Some(id) = body.id.or(body.item_id).filter(|s| !s.trim().is_empty()) {
                    let existing = svc.get_item(&id).filter(|it| it.bot_id == bot_id)
                        .ok_or_else(|| HttpErr::not_found(format!("unknown item for bot: {id}")))?;
                    let item = svc.update_item(BotItemUpdateInput {
                        id: existing.id, title: body.title, description: body.description,
                        status: Some(BotItemStatus::NeedsYou), priority: body.priority,
                        question: Some(Some(question)), note: Some(prompt),
                        author: Some(BotItemAuthor::Bot), artifact: None, attachments: body.attachments,
                    }).map_err(HttpErr::bad_request)?;
                    Ok(Response::ok(json!({ "ok": true, "item": item })))
                } else {
                    let title = body.title.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
                        .unwrap_or_else(|| derive_short_title(&prompt));
                    let item = svc.create_item(BotItemCreateInput {
                        bot_id: bot_id.to_string(),
                        session_id: body.session_id.or_else(|| session_id_header(req)),
                        title, description: body.description, status: Some(BotItemStatus::NeedsYou),
                        priority: body.priority, question: Some(question),
                        artifacts: None, kind: None, attachments: body.attachments,
                    }).map_err(HttpErr::bad_request)?;
                    Ok(Response::created(json!({ "ok": true, "item": item })))
                }
            })
            .post("/v1/bots/items/link", |svc, req| {
                let bot_id = bot_id_header(req)?;
                let body: ItemLinkBody = req.json()?;
                let item_id = require_field(body.id.or(body.item_id), "id")?;
                let target_ref = body.r#ref.trim().to_string();
                let url = body.url.or_else(|| {
                    (body.kind == BotItemLinkKind::PullRequest
                        && (target_ref.starts_with("https://") || target_ref.starts_with("http://")))
                        .then(|| target_ref.clone())
                });
                let item = svc.link_item(Some(bot_id), BotItemLinkInput {
                    item_id, kind: body.kind, r#ref: target_ref, label: body.label, url,
                }).map_err(err_pair)?;
                Ok(Response::ok(json!({ "ok": true, "item": item })))
            })
            .post("/v1/bots/items/unlink", |svc, req| {
                let bot_id = bot_id_header(req)?;
                let body: ItemUnlinkBody = req.json()?;
                let item_id = require_field(body.id.or(body.item_id), "id")?;
                let item = svc.unlink_item(Some(bot_id), &item_id, body.kind, &body.r#ref).map_err(err_pair)?;
                Ok(Response::ok(json!({ "ok": true, "item": item })))
            })
            .get("/v1/bots/automations", |svc, req| {
                Ok(Response::ok(json!({ "ok": true, "automations": svc.list_automations_for_bot(bot_id_header(req)?) })))
            })
            .post("/v1/bots/automations", |svc, req| {
                let body: AutomationCreateBody = req.json()?;
                let automation = svc.create_automation(BotAutomationCreateInput {
                    bot_id: bot_id_header(req)?.to_string(),
                    title: body.title, prompt: body.prompt, kind: body.kind,
                    schedule_kind: body.schedule_kind, schedule_expr: body.schedule_expr, enabled: body.enabled,
                }).map_err(HttpErr::bad_request)?;
                Ok(Response::created(json!({ "ok": true, "automation": automation })))
            })
            .post("/v1/bots/automations/update", |svc, req| {
                let bot_id = bot_id_header(req)?;
                let body: AutomationUpdateBody = req.json()?;
                let id = body.id.or(body.automation_id).filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| HttpErr::bad_request("missing required field 'id'"))?;
                let existing = svc.get_automation(&id).filter(|a| a.bot_id == bot_id)
                    .ok_or_else(|| HttpErr::not_found(format!("unknown automation for bot: {id}")))?;
                let automation = svc.update_automation(BotAutomationUpdateInput {
                    id: existing.id, title: body.title, prompt: body.prompt,
                    schedule_kind: body.schedule_kind, schedule_expr: body.schedule_expr, enabled: body.enabled,
                }).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "automation": automation })))
            })
            .post("/v1/bots/automations/delete", |svc, req| {
                let bot_id = bot_id_header(req)?;
                let body: AutomationDeleteBody = req.json()?;
                let id = body.id.or(body.automation_id).filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| HttpErr::bad_request("missing required field 'id'"))?;
                let existing = svc.get_automation(&id).filter(|a| a.bot_id == bot_id)
                    .ok_or_else(|| HttpErr::not_found(format!("unknown automation for bot: {id}")))?;
                svc.delete_automation(&existing.id).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "deleted": existing.id })))
            })
            .get("/v1/bots/roster", |svc, req| {
                let roster: Vec<Value> = svc.roster_for_bot(bot_id_header(req)?).into_iter().map(|p| json!({
                    "id": p.id, "name": p.name, "folder": p.folder, "role": p.role,
                    "agent": p.agent, "status": p.status, "linkedProjects": p.linked_projects,
                })).collect();
                Ok(Response::ok(json!({ "ok": true, "bots": roster })))
            })
            .post("/v1/bots/handoff", |svc, req| {
                let body: HandoffCreateBody = req.json()?;
                let to_bot = require_field(body.to_bot.or(body.to), "toBot")?;
                let handoff = svc.create_handoff(BotHandoffCreateInput {
                    from_bot_id: bot_id_header(req)?.to_string(),
                    to_bot, kind: body.kind, title: body.title, message: body.message, priority: body.priority,
                }).map_err(HttpErr::bad_request)?;
                Ok(Response::created(json!({ "ok": true, "handoff": handoff })))
            })
            .get("/v1/bots/handoffs", |svc, req| {
                let direction = req.query_param("direction").unwrap_or_else(|| "all".to_string());
                Ok(Response::ok(json!({ "ok": true, "handoffs": svc.list_handoffs_for_bot(bot_id_header(req)?, &direction) })))
            })
            .post("/v1/bots/suggestions", |svc, req| {
                let bot_id = bot_id_header(req)?;
                let body: SuggestionCreateBody = req.json()?;
                match svc.record_suggestion(bot_id, RecordSuggestionInput {
                    bot_id: bot_id.to_string(), title: body.title,
                    rationale: body.rationale.unwrap_or_default(), fingerprint: None,
                    priority: body.priority.unwrap_or(BotItemPriority::Normal),
                    project_path: body.project_path.or(body.project), extra: serde_json::Map::new(),
                }).map_err(HttpErr::bad_request)? {
                    RecordSuggestionResult::Added(s) => Ok(Response::created(json!({ "ok": true, "status": "added", "suggestion": s }))),
                    RecordSuggestionResult::Deduplicated(id) => Ok(Response::ok(json!({ "ok": true, "status": "duplicate", "existingId": id }))),
                }
            })
            .get("/v1/bots/tools", |svc, req| {
                let servers = svc.tools_list(bot_id_header(req)?).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "servers": servers })))
            })
            .post("/v1/bots/tools/test", |svc, req| {
                let body: ToolTestBody = req.json()?;
                let result = svc.tools_test(bot_id_header(req)?, &body.name).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "result": result })))
            })
            .post("/v1/bots/tools/propose", |svc, req| {
                let body: ToolProposeBody = req.json()?;
                let item = svc.propose_tool(
                    bot_id_header(req)?, &body.name, &body.url, body.reason.as_deref(), session_id_header(req),
                ).map_err(HttpErr::bad_request)?;
                Ok(Response::created(json!({ "ok": true, "item": item })))
            })
            .get("/v1/bots/threads", |svc, req| {
                let include_archived = matches!(req.query_param("includeArchived").as_deref(), Some("1" | "true" | "yes"));
                let (main_id, active_id, threads) = svc.session_list(bot_id_header(req)?, include_archived)
                    .map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({
                    "ok": true, "mainSessionId": main_id, "activeSessionId": active_id, "threads": threads,
                })))
            })
            .post("/v1/bots/threads/close", |svc, req| {
                let body: ThreadCloseBody = req.json()?;
                let target = require_field(body.id.or(body.thread_id).or(body.session_id), "id")?;
                let (updated, closed_id, action) = svc.session_close_from_cli(bot_id_header(req)?, &target)
                    .map_err(err_pair)?;
                Ok(Response::ok(json!({
                    "ok": true, "action": action, "threadId": closed_id,
                    "activeSessionId": updated.active_session_id, "remainingThreads": updated.sessions.len(),
                })))
            })
            .post("/v1/bots/main/reset", |svc, req| {
                let session = svc.session_reset_main(bot_id_header(req)?).map_err(HttpErr::bad_request)?;
                Ok(Response::ok(json!({ "ok": true, "session": session })))
            })
    })
}

/// Dispatch one authenticated `/v1/bots/*` request and return `(status_code, json_body)`.
pub fn dispatch(
    service: &BotsService,
    method: &str,
    path: &str,
    query: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> (u16, String) {
    let clean_path = path.split('?').next().unwrap_or(path);
    let effective_query = if query.is_empty() {
        path.split_once('?').map(|(_, q)| q).unwrap_or("")
    } else {
        query
    };
    let req = Request::from_parts(method, clean_path, effective_query, headers.clone(), body.to_vec());
    let resp = bots_router().dispatch(service, req);
    (resp.status, resp.body_string())
}

fn derive_short_title(text: &str) -> String {
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("Question").trim();
    let mut out: String = first.chars().take(64).collect();
    if first.chars().count() > 64 { out.push('…'); }
    out
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryAppendBody { #[serde(default)] text: Option<String>, #[serde(default)] content: Option<String> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceBody { project_id: String, #[serde(default)] text: String }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryNoteBody {
    #[serde(default)] name: Option<String>, #[serde(default)] file: Option<String>,
    #[serde(default)] content: Option<String>, #[serde(default)] text: Option<String>,
    #[serde(default)] append: Option<bool>, #[serde(default)] overwrite: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemCreateBody {
    title: String, #[serde(default)] description: Option<String>, #[serde(default)] status: Option<BotItemStatus>,
    #[serde(default)] priority: Option<BotItemPriority>, #[serde(default)] question: Option<BotItemQuestion>,
    #[serde(default)] artifacts: Option<Vec<String>>, #[serde(default)] session_id: Option<String>,
    #[serde(default)] kind: Option<BotItemKind>, #[serde(default)] attachments: Option<Vec<BotItemAttachmentInput>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemUpdateBody {
    #[serde(default)] id: Option<String>, #[serde(default)] item_id: Option<String>,
    #[serde(default)] title: Option<String>, #[serde(default)] description: Option<String>,
    #[serde(default)] status: Option<BotItemStatus>, #[serde(default)] priority: Option<BotItemPriority>,
    #[serde(default)] question: Option<Option<BotItemQuestion>>, #[serde(default)] note: Option<String>,
    #[serde(default)] author: Option<BotItemAuthor>, #[serde(default)] artifact: Option<String>,
    #[serde(default)] attachments: Option<Vec<BotItemAttachmentInput>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemAskBody {
    #[serde(default)] id: Option<String>, #[serde(default)] item_id: Option<String>,
    #[serde(default)] title: Option<String>, #[serde(default)] description: Option<String>,
    #[serde(default)] prompt: Option<String>, #[serde(default)] question: Option<String>,
    #[serde(default)] options: Option<Vec<String>>, #[serde(default)] priority: Option<BotItemPriority>,
    #[serde(default)] session_id: Option<String>, #[serde(default)] attachments: Option<Vec<BotItemAttachmentInput>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemLinkBody {
    #[serde(default)] id: Option<String>, #[serde(default)] item_id: Option<String>,
    kind: BotItemLinkKind, #[serde(rename = "ref")] r#ref: String,
    #[serde(default)] label: Option<String>, #[serde(default)] url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemUnlinkBody {
    #[serde(default)] id: Option<String>, #[serde(default)] item_id: Option<String>,
    kind: BotItemLinkKind, #[serde(rename = "ref")] r#ref: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutomationCreateBody {
    title: String, prompt: String, #[serde(default)] kind: Option<BotAutomationKind>,
    schedule_kind: BotScheduleKind, schedule_expr: String, #[serde(default)] enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutomationUpdateBody {
    #[serde(default)] id: Option<String>, #[serde(default)] automation_id: Option<String>,
    #[serde(default)] title: Option<String>, #[serde(default)] prompt: Option<String>,
    #[serde(default)] schedule_kind: Option<BotScheduleKind>, #[serde(default)] schedule_expr: Option<String>,
    #[serde(default)] enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutomationDeleteBody { #[serde(default)] id: Option<String>, #[serde(default)] automation_id: Option<String> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HandoffCreateBody {
    #[serde(default)] to_bot: Option<String>, #[serde(default)] to: Option<String>,
    #[serde(default)] kind: Option<BotHandoffKind>, title: String, message: String,
    #[serde(default)] priority: Option<BotItemPriority>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SuggestionCreateBody {
    title: String, #[serde(default)] rationale: Option<String>,
    #[serde(default)] project_path: Option<String>, #[serde(default)] project: Option<String>,
    #[serde(default)] priority: Option<BotItemPriority>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolTestBody { name: String }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolProposeBody { name: String, url: String, #[serde(default)] reason: Option<String> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadCloseBody {
    #[serde(default)] id: Option<String>, #[serde(default)] thread_id: Option<String>,
    #[serde(default)] session_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(headers: &[(&str, &str)]) -> Request {
        let headers = headers.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        Request::from_parts("GET", "/v1/bots/profile", "", headers, Vec::new())
    }

    #[test]
    fn session_id_header_accepts_bot_session_or_generic_session() {
        let both = request(&[("X-MT-Bot-Session-Id", "bot-sess"), ("X-MT-Session-Id", "orch-sess")]);
        assert_eq!(session_id_header(&both).as_deref(), Some("bot-sess"));
        assert_eq!(session_id_header(&request(&[("X-MT-Bot-Session-Id", "bot-sess")])).as_deref(), Some("bot-sess"));
        assert_eq!(session_id_header(&request(&[("X-MT-Session-Id", "orch-sess")])).as_deref(), Some("orch-sess"));
        assert_eq!(session_id_header(&request(&[])), None);
    }
}
