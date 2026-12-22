//! Approval prompts, interactive clarifying question parsing, and wire response builders.

use mt_gpui_chat::model::approval::{TuiPermissionMode, TuiPermissionOption, TuiPermissionPrompt};
use mt_gpui_chat::view::state::ApprovalAction;
use serde_json::{json, Value};

use super::{AgentKind, ApprovalKind, ChatSessionState, Effect, PendingApproval, UserQuestionItem};

pub const MCP_STATUS_REQUEST_ID: &str = "mt-gpui-mcp-status";

fn parse_questions(container: &Value, codex_shape: bool) -> Vec<UserQuestionItem> {
    let Some(questions) = container.get("questions").and_then(Value::as_array) else { return Vec::new(); };
    let trim_field = |o: &serde_json::Map<String, Value>, k: &str| {
        o.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    };
    let mut out = Vec::new();
    for value in questions {
        let Some(rec) = value.as_object() else { continue; };
        let header = trim_field(rec, "header");
        let options: Vec<String> = rec.get("options").and_then(Value::as_array).map(|items| {
            items.iter().filter_map(|i| i.get("label").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)).collect()
        }).unwrap_or_default();
        let raw_q = trim_field(rec, "question");
        if !codex_shape && raw_q.is_none() && options.is_empty() { continue; }
        let question = raw_q.or_else(|| codex_shape.then(|| header.clone()).flatten())
            .unwrap_or_else(|| format!("Question {}", out.len() + 1));
        let id = if codex_shape { trim_field(rec, "id").unwrap_or_else(|| question.clone()) } else { question.clone() };
        out.push(UserQuestionItem {
            id, question, header, options,
            multi_select: !codex_shape && rec.get("multiSelect").and_then(Value::as_bool) == Some(true),
        });
    }
    out
}

pub(super) fn parse_claude_questions(input: &Value) -> Vec<UserQuestionItem> { parse_questions(input, false) }
pub(super) fn parse_codex_questions(params: &Value) -> Vec<UserQuestionItem> { parse_questions(params, true) }

pub(super) fn question_prompt_for(question: &UserQuestionItem, title: String) -> TuiPermissionPrompt {
    let mut options: Vec<TuiPermissionOption> = question.options.iter().enumerate()
        .map(|(index, label)| TuiPermissionOption { label: label.clone(), index, digit: None }).collect();
    if options.is_empty() { options.push(TuiPermissionOption { label: "Submit".into(), index: 0, digit: None }); }
    TuiPermissionPrompt { title, options, selected: 0, mode: TuiPermissionMode::Arrow }
}

pub(super) fn question_title_for(q: &UserQuestionItem, index: usize, total: usize) -> String {
    let prefix = if total > 1 { format!("({}/{}) ", index + 1, total) } else { String::new() };
    match q.header.as_deref() {
        Some(h) => format!("{prefix}{h}: {}", q.question),
        None => format!("{prefix}{}", q.question),
    }
}

pub fn abort_line(agent: AgentKind, tab_id: &str) -> Option<String> {
    match agent {
        AgentKind::Pi => Some(json!({ "type": "abort" }).to_string()),
        AgentKind::Claude => Some(json!({ "type": "control_request", "request_id": format!("abort-{tab_id}"), "request": { "subtype": "interrupt" } }).to_string()),
        AgentKind::Codex => None,
    }
}

fn claude_control_ok(request_id: &str, response: Value) -> Effect {
    Effect::SendLine(json!({ "type": "control_response", "response": { "subtype": "success", "request_id": request_id, "response": response } }).to_string())
}

fn jsonrpc_ok(rpc_id: &Value, result: Value) -> Effect {
    Effect::SendLine(json!({ "jsonrpc": "2.0", "id": rpc_id, "result": result }).to_string())
}

fn chosen_label(pending: &PendingApproval, index: usize, err: &str) -> Result<String, String> {
    pending.prompt.options.iter().find(|o| o.index == index).map(|o| o.label.clone()).ok_or_else(|| err.into())
}

pub(super) fn answer_for(session: &mut ChatSessionState, pending: &PendingApproval, action: &ApprovalAction) -> Result<Vec<Effect>, String> {
    match &pending.kind {
        ApprovalKind::PiExtension { request_id, method } => {
            let payload = match action {
                ApprovalAction::Choose { index, .. } => {
                    let label = chosen_label(pending, *index, "Unknown approval option")?;
                    if method == "confirm" {
                        let yes = matches!(label.to_ascii_lowercase().as_str(), "yes" | "allow" | "allow once" | "approve");
                        json!({ "type": "extension_ui_response", "id": request_id, "confirmed": yes })
                    } else { json!({ "type": "extension_ui_response", "id": request_id, "value": label }) }
                }
                ApprovalAction::Custom(text) => if method == "confirm" {
                    let yes = matches!(text.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "true" | "allow" | "ok");
                    json!({ "type": "extension_ui_response", "id": request_id, "confirmed": yes })
                } else { json!({ "type": "extension_ui_response", "id": request_id, "value": text }) },
                ApprovalAction::Cancel => json!({ "type": "extension_ui_response", "id": request_id, "cancelled": true }),
            };
            session.add_system(format!("Answered approval: {}", pending.title));
            Ok(vec![Effect::SendLine(payload.to_string())])
        }
        ApprovalKind::ClaudePermission { request_id, tool, input } => {
            let (allow, always, note) = match action {
                ApprovalAction::Choose { index, .. } => {
                    let lower = chosen_label(pending, *index, "Unknown approval option")?.to_ascii_lowercase();
                    let allow = lower.starts_with("allow");
                    (allow, lower.contains("always"), if allow { format!("Allowed {tool}") } else { format!("Denied {tool}") })
                }
                ApprovalAction::Custom(text) => (false, false, format!("Denied {tool}: {text}")),
                ApprovalAction::Cancel => (false, false, format!("Denied {tool}")),
            };
            let response = if allow { json!({ "behavior": "allow", "updatedInput": input }) } else {
                let reason = match action { ApprovalAction::Custom(t) => t.as_str(), _ => "The user denied this action in the chat view." };
                json!({ "behavior": "deny", "message": reason })
            };
            let msg = if allow && always { session.claude_allow_always.insert(tool.clone()); format!("{note} for this session") } else { note };
            session.add_system(msg);
            Ok(vec![claude_control_ok(request_id, response)])
        }
        ApprovalKind::ClaudeQuestion { request_id, input, questions, index, answers } => {
            if matches!(action, ApprovalAction::Cancel) {
                session.add_system("Cancelled Claude question.");
                return Ok(vec![claude_control_ok(request_id, json!({ "behavior": "deny", "message": "The user cancelled the question." }))]);
            }
            let chosen = match action {
                ApprovalAction::Choose { index: i, .. } => chosen_label(pending, *i, "Unknown question option")?,
                ApprovalAction::Custom(text) => text.trim().into(),
                ApprovalAction::Cancel => unreachable!(),
            };
            let mut next_answers = answers.clone();
            if let Some(q) = questions.get(*index) { next_answers.insert(q.question.clone(), Value::String(chosen)); }
            if let Some(next_q) = questions.get(*index + 1) {
                let title = question_title_for(next_q, *index + 1, questions.len());
                session.approval = Some(PendingApproval {
                    kind: ApprovalKind::ClaudeQuestion {
                        request_id: request_id.clone(), input: input.clone(), questions: questions.clone(), index: *index + 1, answers: next_answers,
                    },
                    prompt: question_prompt_for(next_q, title.clone()),
                    title,
                });
                session.status = "Waiting for approval".into();
                return Ok(Vec::new());
            }
            let mut updated_input = input.clone();
            if let Some(obj) = updated_input.as_object_mut() { obj.insert("answers".into(), Value::Object(next_answers)); }
            else { updated_input = json!({ "answers": Value::Object(next_answers) }); }
            session.add_system("Answered Claude question.");
            Ok(vec![claude_control_ok(request_id, json!({ "behavior": "allow", "updatedInput": updated_input }))])
        }
        ApprovalKind::CodexUserInput { rpc_id, questions, index, answers } => {
            if matches!(action, ApprovalAction::Cancel) {
                session.add_system("Cancelled Codex question.");
                return Ok(vec![jsonrpc_ok(rpc_id, json!({ "answers": {} }))]);
            }
            let chosen = match action {
                ApprovalAction::Choose { index: i, .. } => chosen_label(pending, *i, "Unknown question option")?,
                ApprovalAction::Custom(text) => text.trim().into(),
                ApprovalAction::Cancel => unreachable!(),
            };
            let mut next_answers = answers.clone();
            if let Some(q) = questions.get(*index) { next_answers.insert(q.id.clone(), json!({ "answers": [chosen] })); }
            if let Some(next_q) = questions.get(*index + 1) {
                let title = question_title_for(next_q, *index + 1, questions.len());
                session.approval = Some(PendingApproval {
                    kind: ApprovalKind::CodexUserInput {
                        rpc_id: rpc_id.clone(), questions: questions.clone(), index: *index + 1, answers: next_answers,
                    },
                    prompt: question_prompt_for(next_q, title.clone()),
                    title,
                });
                session.status = "Waiting for approval".into();
                return Ok(Vec::new());
            }
            session.add_system("Answered Codex question.");
            Ok(vec![jsonrpc_ok(rpc_id, json!({ "answers": Value::Object(next_answers) }))])
        }
        ApprovalKind::CodexServer { rpc_id, method, params } => {
            let result = if method == "item/tool/requestUserInput" {
                codex_user_input_fallback(pending, params, action)?
            } else {
                let (yes, always) = match action {
                    ApprovalAction::Choose { index, .. } => {
                        let lower = chosen_label(pending, *index, "Unknown approval option")?.to_ascii_lowercase();
                        (lower.contains("allow") || lower.contains("approve"), lower.contains("always"))
                    }
                    ApprovalAction::Custom(text) => (matches!(text.trim().to_ascii_lowercase().as_str(), "y" | "yes" | "allow" | "approve"), false),
                    ApprovalAction::Cancel => (false, false),
                };
                codex_approval_result(method, params, yes, always)
            };
            session.add_system(format!("Answered approval: {}", pending.title));
            Ok(vec![jsonrpc_ok(rpc_id, result)])
        }
    }
}

fn codex_user_input_fallback(pending: &PendingApproval, params: &Value, action: &ApprovalAction) -> Result<Value, String> {
    let mut answers = serde_json::Map::new();
    let qs = params.get("questions").and_then(Value::as_array);
    match action {
        ApprovalAction::Custom(text) => if let Some(questions) = qs {
            for q in questions {
                if let Some(id) = q.get("id").and_then(Value::as_str) { answers.insert(id.into(), json!({ "answers": [text.as_str()] })); }
            }
        },
        ApprovalAction::Choose { index, .. } => {
            let lower = chosen_label(pending, *index, "Unknown approval option")?.to_ascii_lowercase();
            if let Some(questions) = qs {
                for q in questions {
                    if let Some(id) = q.get("id").and_then(Value::as_str) {
                        let val = if lower == "decline" { "Declined" } else {
                            q.get("options").and_then(Value::as_array).and_then(|o| o.first()).and_then(|o| o.get("label")).and_then(Value::as_str).unwrap_or("Accepted")
                        };
                        answers.insert(id.into(), json!({ "answers": [val] }));
                    }
                }
            }
        }
        ApprovalAction::Cancel => {}
    }
    Ok(json!({ "answers": Value::Object(answers) }))
}

pub(super) fn codex_approval_result(method: &str, params: &Value, yes: bool, always: bool) -> Value {
    if method == "item/permissions/requestApproval" {
        return if yes {
            json!({ "permissions": params.get("permissions").cloned().unwrap_or_else(|| json!({})), "scope": if always { "session" } else { "turn" } })
        } else { json!({ "permissions": {}, "scope": "turn" }) };
    }
    if method == "mcpServer/elicitation/request" {
        return if yes {
            let content = if params.get("mode").and_then(Value::as_str) == Some("form") { json!({}) } else { Value::Null };
            json!({ "action": "accept", "content": content, "_meta": null })
        } else { json!({ "action": "decline", "content": null, "_meta": null }) };
    }
    let offered: Vec<&str> = params.get("availableDecisions").and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
    let has = |d: &str| offered.is_empty() || offered.contains(&d);
    let decision = if !yes { if has("decline") { "decline" } else { "cancel" } }
        else if always && has("acceptForSession") { "acceptForSession" }
        else { "accept" };
    json!({ "decision": decision })
}
