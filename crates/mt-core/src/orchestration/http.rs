//! Loopback HTTP control server (`mt_host::loopback_http::Router`), request DTOs, and model catalog.

use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use mt_host::agent_kind::AgentKind;
use mt_host::loopback_http::{read_request, HttpErr, HttpLimits, Request, Response, Router};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{trim_opt, OrchestrationService};
use crate::lock::LockOrRecover;

const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SpawnRequest {
    pub task: String,
    #[serde(default)] pub agent: Option<String>,
    #[serde(default)] pub cwd: Option<String>,
    #[serde(default)] pub title: Option<String>,
    #[serde(default)] pub provider: Option<String>,
    #[serde(default)] pub model: Option<String>,
    #[serde(default)] pub permission: Option<String>,
    #[serde(default)] pub effort: Option<String>,
    #[serde(default)] pub send_key: Option<String>,
    #[serde(default)] pub timeout_secs: Option<u64>,
    #[serde(default)] pub worktree: bool,
    #[serde(default)] pub run_id: Option<String>,
    #[serde(default)] pub task_id: Option<String>,
    #[serde(default)] pub item_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SendRequest { pub worker_id: String, pub message: String }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AskRequest {
    #[serde(default)] pub worker_id: Option<String>,
    pub question: String,
    #[serde(default)] pub options: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DoneRequest {
    #[serde(default)] pub worker_id: Option<String>,
    pub summary: String,
    #[serde(default)] pub status: Option<String>,
    #[serde(default)] pub artifacts: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StopRequest {
    #[serde(default)] pub worker_id: Option<String>,
    #[serde(default)] pub all: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ResumeRequest {
    pub worker_id: String,
    #[serde(default)] pub message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunCreateRequest { pub title: String }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct TaskCreateRequest {
    pub run_id: String,
    pub title: String,
    #[serde(default)] pub description: Option<String>,
    #[serde(default)] pub deps: Vec<String>,
    #[serde(default)] pub requires_gate: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GateDecideRequest {
    pub task_id: String,
    pub approved: bool,
    #[serde(default)] pub note: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct CleanupRequest { pub dry_run: bool, pub include_dirty: bool }

#[derive(Debug, Clone)]
pub(super) struct Caller {
    pub session_id: String,
    pub worker_id_header: Option<String>,
    pub role_header: Option<String>,
    pub bot_id_header: Option<String>,
}

pub(super) fn parse_json<T: DeserializeOwned>(req: &Request, label: &str) -> Result<T, HttpErr> {
    req.json_with_limit(MAX_BODY_BYTES)
        .map_err(|e| HttpErr::new(e.status, format!("invalid {label} payload: {}", e.message)))
}

fn extract_caller(req: &Request) -> Result<Caller, HttpErr> {
    let session_id = trim_opt(req.header("x-mt-session-id"))
        .or_else(|| trim_opt(req.header("x-mt-bot-session-id")))
        .ok_or_else(|| HttpErr::bad_request("missing X-MT-Session-Id header"))?;
    Ok(Caller {
        session_id,
        worker_id_header: req.header("x-mt-worker-id").map(ToOwned::to_owned),
        role_header: req.header("x-mt-orch-role").map(ToOwned::to_owned),
        bot_id_header: req.header("x-mt-bot-id").map(ToOwned::to_owned),
    })
}

pub(super) fn build_router() -> Router<OrchestrationService> {
    Router::<OrchestrationService>::new()
        .before(|_svc, req| {
            let sid = req.header("x-mt-bot-session-id").or_else(|| req.header("x-mt-session-id"))
                .map(str::trim).filter(|s| !s.is_empty());
            crate::host_spi::check_http_policy(sid, &req.method, &req.path).map_err(HttpErr::forbidden)?;
            let _ = extract_caller(req)?;
            Ok(())
        })
        .get("/v1/models", |svc, req| svc.handle_models(req).map(Response::ok))
        .get("/v1/workers", |svc, req| Ok(Response::ok(json!({ "ok": true, "workers": svc.list_workers(&extract_caller(req)?.session_id) }))))
        .post("/v1/spawn", |svc, req| svc.handle_spawn(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/orch/spawn", |svc, req| svc.handle_spawn(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/orch/cleanup", |svc, req| svc.handle_cleanup(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/send", |svc, req| svc.handle_send(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/ask", |svc, req| svc.handle_ask(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/done", |svc, req| svc.handle_done(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/stop", |svc, req| svc.handle_stop(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/reset-breaker", |svc, req| svc.handle_reset_breaker(&extract_caller(req)?).map(Response::ok))
        .post("/v1/resume", |svc, req| svc.handle_resume(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/run/create", |svc, req| svc.handle_run_create(&extract_caller(req)?, req).map(Response::ok))
        .get("/v1/runs", |svc, req| Ok(Response::ok(json!({ "ok": true, "runs": svc.list_runs(Some(&extract_caller(req)?.session_id)) }))))
        .post("/v1/task/create", |svc, req| svc.handle_task_create(&extract_caller(req)?, req).map(Response::ok))
        .get("/v1/tasks", |svc, req| svc.handle_tasks_list(&extract_caller(req)?, req).map(Response::ok))
        .post("/v1/gate/decide", |svc, req| svc.handle_gate_decide(&extract_caller(req)?, req).map(Response::ok))
}

pub(super) fn serve_loop(listener: TcpListener, service: Arc<OrchestrationService>, shutdown: Arc<AtomicBool>) {
    for stream in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) { break; }
        let Ok(stream) = stream else { continue };
        let svc = Arc::clone(&service);
        thread::spawn(move || handle_connection(stream, &svc));
    }
}

fn handle_connection(mut stream: TcpStream, service: &OrchestrationService) {
    let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
    let limits = HttpLimits { max_header_bytes: MAX_HEADER_BYTES, max_body_bytes: MAX_BODY_BYTES };
    let response = match read_request(&mut stream, &limits) {
        Ok(req) => service.dispatch_request(req),
        Err(err) => err.into_response(),
    };
    let _ = response.write_to(&mut stream);
}

impl OrchestrationService {
    pub(super) fn dispatch_request(&self, req: Request) -> Response {
        if let Err(err) = req.verify_bearer_token(&self.token) { return err.into_response(); }
        if req.method == "GET" && req.path == "/v1/health" { return Response::ok(json!({ "ok": true })); }
        if let Some((status, body_str)) = crate::host_spi::dispatch_http(
            &req.method, &req.path, &req.query, &req.headers, &req.body,
        ) {
            let val = serde_json::from_str::<Value>(&body_str).unwrap_or_else(|_| json!({ "ok": false, "error": body_str }));
            return Response::json(status, val);
        }
        self.router.dispatch(self, req)
    }

    fn handle_models(&self, req: &Request) -> Result<Value, HttpErr> {
        let agent_filter = req.query_param("agent").and_then(|v| trim_opt(Some(&v))).map(|raw| {
            AgentKind::parse(&raw).map(|k| k.as_str().to_string())
                .ok_or_else(|| HttpErr::bad_request(format!("unsupported agent '{raw}'; allowed: pi, claude, codex")))
        }).transpose()?;
        Ok(json!({ "ok": true, "models": self.runtime.list_models(agent_filter.as_deref()) }))
    }
}

static CLAUDE_MODELS_CACHE: OnceLock<Mutex<Vec<Value>>> = OnceLock::new();

pub fn cache_claude_models(models: Vec<Value>) {
    if !models.is_empty() {
        *CLAUDE_MODELS_CACHE.get_or_init(|| Mutex::new(Vec::new())).lock_or_recover() = models;
    }
}

pub(super) fn validate_model_token(name: &str, value: &str) -> Result<(), HttpErr> {
    if value.contains(['\n', '\r', '"', '\0']) {
        return Err(HttpErr::bad_request(format!("{name} contains disallowed characters")));
    }
    Ok(())
}

pub(super) fn resolve_provider_and_model(
    agent: &str, raw_provider: Option<&str>, raw_model: Option<&str>,
) -> Result<(Option<String>, Option<String>), HttpErr> {
    let (mut provider, mut model) = (trim_opt(raw_provider), trim_opt(raw_model));
    if let Some(p) = &provider { validate_model_token("provider", p)?; }
    if let Some(m) = &model { validate_model_token("model", m)?; }
    if agent == "claude" || agent == "codex" {
        if provider.is_some() {
            return Err(HttpErr::bad_request(format!(
                "provider is only supported for agent 'pi'; for '{agent}' pass the full model id via --model"
            )));
        }
        return Ok((None, model));
    }
    if provider.is_none() {
        if let Some((p, id)) = model.as_deref().and_then(|m| m.split_once('/')) {
            let (p, id) = (p.trim(), id.trim());
            if !p.is_empty() && !id.is_empty() { provider = Some(p.to_string()); model = Some(id.to_string()); }
        }
    }
    if provider.is_some() && model.is_none() {
        return Err(HttpErr::bad_request("provider must be given together with model"));
    }
    Ok((provider, model))
}

pub(super) fn resolve_effort(agent: &str, raw: Option<&str>) -> Result<Option<String>, HttpErr> {
    raw.map_or(Ok(None), |level| crate::chat_process::validate_effort(agent, level).map_err(HttpErr::bad_request))
}

fn model_row(id: &str, name: Option<&str>, source: &str) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), Value::String(id.to_string()));
    if let Some(n) = name.filter(|n| !n.is_empty() && *n != id) { obj.insert("name".into(), Value::String(n.to_string())); }
    obj.insert("source".into(), Value::String(source.to_string()));
    Value::Object(obj)
}
fn compact_pi_models(raw: Vec<Value>) -> Vec<Value> {
    raw.into_iter().filter_map(|entry| {
        let obj = entry.as_object()?;
        let id = trim_opt(obj.get("id").and_then(Value::as_str))?;
        let mut item = serde_json::Map::new();
        if let Some(p) = trim_opt(obj.get("provider").and_then(Value::as_str)) {
            item.insert("spec".into(), Value::String(format!("{p}/{id}")));
            item.insert("provider".into(), Value::String(p));
        }
        if let Some(n) = trim_opt(obj.get("name").and_then(Value::as_str)).filter(|n| n != &id) {
            item.insert("name".into(), Value::String(n));
        }
        item.insert("id".into(), Value::String(id));
        Some(Value::Object(item))
    }).collect()
}

fn read_claude_settings_models() -> Vec<(String, &'static str)> {
    let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) else { return Vec::new() };
    let Ok(raw) = fs::read_to_string(PathBuf::from(home).join(".claude").join("settings.json")) else { return Vec::new() };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else { return Vec::new() };
    let mut ids = Vec::new();
    if let Some(m) = trim_opt(parsed.get("model").and_then(Value::as_str)) { ids.push((m, "settings.model")); }
    if let Some(arr) = parsed.get("availableModels").and_then(Value::as_array) {
        ids.extend(arr.iter().filter_map(|v| trim_opt(v.as_str())).map(|s| (s, "settings.availableModels")));
    }
    if let Some(env) = parsed.get("env").and_then(Value::as_object) {
        for key in ["ANTHROPIC_MODEL", "ANTHROPIC_DEFAULT_SONNET_MODEL", "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL", "ANTHROPIC_SMALL_FAST_MODEL"] {
            if let Some(s) = trim_opt(env.get(key).and_then(Value::as_str)) { ids.push((s, "settings.env")); }
        }
    }
    ids
}

fn discover_claude_models() -> Vec<Value> {
    let (mut seen, mut out) = (Vec::<String>::new(), Vec::new());
    let mut push = |id: &str, name: Option<&str>, source: &str| {
        let key = id.to_ascii_lowercase();
        if !seen.contains(&key) { seen.push(key); out.push(model_row(id, name, source)); }
    };
    if let Some(cache) = CLAUDE_MODELS_CACHE.get() {
        for entry in cache.lock_or_recover().clone() {
            if let Some(obj) = entry.as_object() {
                let id = obj.get("value").or_else(|| obj.get("id")).and_then(Value::as_str).map(str::trim).unwrap_or("");
                let name = obj.get("displayName").or_else(|| obj.get("name")).and_then(Value::as_str).map(str::trim);
                if !id.is_empty() { push(id, name, "claude.initialize"); }
            }
        }
    }
    for (id, source) in read_claude_settings_models() { push(&id, None, source); }
    for alias in ["default", "sonnet", "opus", "haiku"] { push(alias, None, "alias"); }
    out
}

pub fn discover_models(agent: Option<&str>) -> Value {
    let mut map = serde_json::Map::new();
    if agent.is_none() || agent == Some("pi") {
        let v = crate::chat_process::pi_models().map(|r| Value::Array(compact_pi_models(r)))
            .unwrap_or_else(|err| json!({ "error": err }));
        map.insert("pi".into(), v);
    }
    if agent.is_none() || agent == Some("claude") {
        map.insert("claude".into(), Value::Array(discover_claude_models()));
    }
    if agent.is_none() || agent == Some("codex") {
        let v = crate::chat_process::list_codex_models()
            .map(|ms| Value::Array(ms.into_iter().map(|m| model_row(&m.id, Some(&m.name), "codex.modelList")).collect()))
            .unwrap_or_else(|err| json!({ "error": err }));
        map.insert("codex".into(), v);
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(path: &str, headers: &[(&str, &str)]) -> Request {
        let headers = headers.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        Request::from_parts("GET", path, "", headers, Vec::new())
    }

    #[test]
    fn extract_caller_falls_back_to_bot_session_header() {
        let caller = extract_caller(&request("/v1/bots/items", &[("X-MT-Bot-Session-Id", "bot-sess-1")])).unwrap();
        assert_eq!(caller.session_id, "bot-sess-1");
    }

    #[test]
    fn extract_caller_prefers_session_header_and_rejects_missing() {
        let both = request("/v1/workers", &[("X-MT-Session-Id", "orch-sess"), ("X-MT-Bot-Session-Id", "bot-sess")]);
        assert_eq!(extract_caller(&both).unwrap().session_id, "orch-sess");
        assert_eq!(extract_caller(&request("/v1/workers", &[])).unwrap_err().status, 400);
    }
}
