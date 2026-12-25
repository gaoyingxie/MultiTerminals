//! Pure Codex protocol readers: permissions, catalogs, history/rollout readers, usage, and diffs.

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::model::context::cache_hit_rate;
use crate::model::types::{ChatCommand, ChatImage, ChatPermission, ChatRowModel, ChatUsage, JournalRecord, ModelChoice};
use crate::model::util::{
    compile_regex, js_is_space, obj_get, obj_list, obj_num, obj_str, parse_timestamp_ms,
    NON_WS_CLASS, WS_CLASS,
};

fn num_of(v: Option<&Value>) -> f64 { v.and_then(Value::as_f64).filter(|n| n.is_finite()).unwrap_or(0.0) }
fn str_of(v: Option<&Value>) -> &str { v.and_then(Value::as_str).unwrap_or("") }
fn error_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(o) => obj_str(o.as_object(), "message").to_string(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodexApprovalPolicy { Untrusted, OnRequest, Never }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodexSandbox { ReadOnly, WorkspaceWrite, DangerFullAccess }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CodexSandboxPolicy {
    WorkspaceWrite {
        #[serde(rename = "writableRoots")] writable_roots: Vec<String>,
        #[serde(rename = "networkAccess")] network_access: bool,
        #[serde(rename = "excludeTmpdirEnvVar")] exclude_tmpdir_env_var: bool,
        #[serde(rename = "excludeSlashTmp")] exclude_slash_tmp: bool,
    },
    ReadOnly { #[serde(rename = "networkAccess")] network_access: bool },
    DangerFullAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexPermissionConfig {
    #[serde(rename = "approvalPolicy")] pub approval_policy: CodexApprovalPolicy,
    pub sandbox: CodexSandbox,
    #[serde(rename = "sandboxPolicy")] pub sandbox_policy: CodexSandboxPolicy,
}

fn workspace_write(network_access: bool) -> CodexSandboxPolicy {
    CodexSandboxPolicy::WorkspaceWrite {
        writable_roots: Vec::new(), network_access, exclude_tmpdir_env_var: false, exclude_slash_tmp: false,
    }
}

pub fn codex_permission_config(permission: ChatPermission) -> CodexPermissionConfig {
    use CodexApprovalPolicy as A;
    use CodexSandbox as S;
    let (approval_policy, sandbox, sandbox_policy) = match permission {
        ChatPermission::Manual => (A::Untrusted, S::WorkspaceWrite, workspace_write(false)),
        ChatPermission::AcceptEdits => (A::OnRequest, S::WorkspaceWrite, workspace_write(false)),
        ChatPermission::Plan => (A::OnRequest, S::ReadOnly, CodexSandboxPolicy::ReadOnly { network_access: false }),
        ChatPermission::BypassPermissions => (A::Never, S::DangerFullAccess, CodexSandboxPolicy::DangerFullAccess),
        ChatPermission::Auto | ChatPermission::DontAsk => (A::Never, S::WorkspaceWrite, workspace_write(true)),
    };
    CodexPermissionConfig { approval_policy, sandbox, sandbox_policy }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexSkill { pub name: String, pub description: String, pub path: String }

pub fn codex_skills(result: &Value) -> Vec<CodexSkill> {
    let (mut skills, mut seen) = (Vec::new(), HashSet::new());
    for group in obj_list(result.as_object(), "data") {
        for value in obj_list(group.as_object(), "skills") {
            let s = value.as_object();
            let name = obj_str(s, "name");
            if name.is_empty() || obj_get(s, "enabled").and_then(Value::as_bool) == Some(false) || !seen.insert(name.to_string()) {
                continue;
            }
            let short = obj_str(s, "shortDescription");
            skills.push(CodexSkill {
                name: name.to_string(),
                description: if short.is_empty() { obj_str(s, "description") } else { short }.to_string(),
                path: obj_str(s, "path").to_string(),
            });
        }
    }
    skills
}

pub fn codex_commands(skills: &[CodexSkill]) -> Vec<ChatCommand> {
    const BUILTINS: &[(&str, &str, Option<&str>)] = &[
        ("resume", "Resume a past Codex thread in this folder", None),
        ("clear", "Clear the chat and start a new thread", None),
        ("new", "Start a new thread", None),
        ("compact", "Summarize the thread to free up context", None),
        ("review", "Review uncommitted changes, or whatever the instructions name", Some("[instructions]")),
        ("fork", "Continue in a copy of this thread; the original stays on disk", None),
    ];
    let mut out: Vec<ChatCommand> = BUILTINS.iter().map(|(n, d, h)| ChatCommand {
        name: (*n).into(), description: (*d).into(), source: "builtin".into(), argument_hint: h.map(str::to_string),
    }).collect();
    let names: HashSet<&str> = BUILTINS.iter().map(|(n, _, _)| *n).collect();
    for s in skills {
        if !names.contains(s.name.as_str()) {
            out.push(ChatCommand { name: s.name.clone(), description: s.description.clone(), source: "skill".into(), argument_hint: None });
        }
    }
    out
}

fn efforts_of(model: Option<&Map<String, Value>>) -> Vec<String> {
    obj_list(model, "supportedReasoningEfforts").iter()
        .map(|e| obj_str(e.as_object(), "reasoningEffort"))
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn codex_model_choices(models: &[Value], active: Option<&str>) -> Vec<ModelChoice> {
    let (mut choices, mut seen) = (Vec::new(), HashSet::new());
    for value in models {
        let m = value.as_object();
        let id = match obj_str(m, "model") { "" => obj_str(m, "id"), s => s };
        if id.is_empty() || seen.contains(id) || (obj_get(m, "hidden").and_then(Value::as_bool) == Some(true) && Some(id) != active) {
            continue;
        }
        seen.insert(id.to_string());
        let efforts = efforts_of(m);
        let display = obj_str(m, "displayName");
        choices.push(ModelChoice {
            provider: "codex".into(),
            id: id.into(),
            name: if display.is_empty() { id } else { display }.into(),
            context_window: None,
            effort_levels: (!efforts.is_empty()).then_some(efforts),
        });
    }
    if let Some(a) = active.filter(|a| !a.is_empty() && !seen.contains(*a)) {
        choices.insert(0, ModelChoice {
            provider: "codex".into(), id: a.into(), name: a.into(), context_window: None, effort_levels: None,
        });
    }
    choices
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexModelCatalog {
    pub models: Vec<ModelChoice>,
    pub efforts: BTreeMap<String, Vec<String>>,
    #[serde(rename = "defaultEfforts")] pub default_efforts: BTreeMap<String, String>,
    #[serde(rename = "defaultModel")] pub default_model: Option<String>,
}

pub fn codex_models_from_response(response: &Value, active: Option<&str>) -> CodexModelCatalog {
    let rows = response.as_array().map(Vec::as_slice).unwrap_or_else(|| obj_list(response.as_object(), "data"));
    let (mut efforts, mut default_efforts, mut default_model) = (BTreeMap::new(), BTreeMap::new(), None);
    for value in rows {
        let m = value.as_object();
        let id = match obj_str(m, "model") { "" => obj_str(m, "id"), s => s };
        if id.is_empty() { continue; }
        let levels = efforts_of(m);
        if !levels.is_empty() { efforts.insert(id.into(), levels); }
        let preset = obj_str(m, "defaultReasoningEffort");
        if !preset.is_empty() { default_efforts.insert(id.into(), preset.into()); }
        if default_model.is_none() && obj_get(m, "isDefault").and_then(Value::as_bool) == Some(true) {
            default_model = Some(id.into());
        }
    }
    CodexModelCatalog { models: codex_model_choices(rows, active), efforts, default_efforts, default_model }
}

static CMD_SPLIT_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(&format!(r#"^{WS_CLASS}*(?:"([^"]+)"|({NON_WS_CLASS}+)){WS_CLASS}+(?s:(.*))$"#))
});
static SCRIPT_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    compile_regex(&format!(r"(?i)^(?:-[A-Za-z0-9_]+{WS_CLASS}+)*?(?:-command|-c|-lc|/c){WS_CLASS}+(?s:(.*))$"))
});

fn is_shell_exe(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(stem, "pwsh" | "powershell" | "bash" | "sh" | "zsh" | "cmd")
}

fn is_script_flag(flag: &str) -> bool {
    matches!(flag.to_ascii_lowercase().as_str(), "-command" | "-c" | "-lc" | "/c")
}

fn base_name(path: &str) -> &str { path.rsplit(['\\', '/']).next().unwrap_or(path) }

fn unquote(text: &str) -> String {
    if text.len() >= 2 && text.starts_with('\'') && text.ends_with('\'') {
        return text[1..text.len() - 1].replace("'\\''", "'").replace("''", "'");
    }
    if text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
        return text[1..text.len() - 1].replace("\\\"", "\"");
    }
    text.to_string()
}

fn codex_command_line_opt(command: Option<&Value>) -> String {
    if let Some(Value::Array(items)) = command {
        let argv: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
        if argv.len() >= 3 && is_shell_exe(base_name(argv[0])) && is_script_flag(argv[argv.len() - 2]) {
            return argv[argv.len() - 1].to_string();
        }
        return argv.iter()
            .map(|p| if p.chars().any(js_is_space) { format!("\"{p}\"") } else { (*p).to_string() })
            .collect::<Vec<_>>()
            .join(" ");
    }
    let line = str_of(command);
    let Some(caps) = CMD_SPLIT_RE.as_ref().and_then(|re| re.captures(line)) else { return line.into(); };
    let prog = caps.get(1).or_else(|| caps.get(2)).map_or("", |m| m.as_str());
    if !is_shell_exe(base_name(prog)) { return line.into(); }
    let rest = caps.get(3).map_or("", |m| m.as_str());
    let Some(script) = SCRIPT_RE.as_ref().and_then(|re| re.captures(rest)) else { return line.into(); };
    unquote(script.get(1).map_or("", |m| m.as_str()).trim())
}

pub fn codex_command_line(command: &Value) -> String { codex_command_line_opt(Some(command)) }

struct CodexChange { path: String, kind: String, diff: String, move_path: String }

fn percent_decode(text: &str) -> Option<String> {
    let (b, mut out, mut i) = (text.as_bytes(), Vec::with_capacity(text.len()), 0);
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() { return None; }
            out.push(((b[i + 1] as char).to_digit(16)? * 16 + (b[i + 2] as char).to_digit(16)?) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn file_path(value: Option<&Value>) -> String {
    let text = str_of(value);
    let Some(raw) = text.strip_prefix("file:///") else { return text.into(); };
    let path = percent_decode(raw).unwrap_or_else(|| raw.into());
    let b = path.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/' {
        path.replace('/', "\\")
    } else {
        format!("/{path}")
    }
}

fn codex_changes_opt(value: Option<&Value>) -> Vec<CodexChange> {
    if let Some(items) = value.and_then(Value::as_array) {
        return items.iter().filter_map(|e| {
            let c = e.as_object();
            let path = obj_str(c, "path");
            if path.is_empty() { return None; }
            let kind_obj = obj_get(c, "kind").and_then(Value::as_object);
            let k = obj_str(kind_obj, "type");
            Some(CodexChange {
                path: path.into(),
                kind: if k.is_empty() { "update" } else { k }.into(),
                diff: obj_str(c, "diff").into(),
                move_path: obj_str(kind_obj, "move_path").into(),
            })
        }).collect();
    }
    let Some(map) = value.and_then(Value::as_object) else { return Vec::new(); };
    map.iter().map(|(path, e)| {
        let c = e.as_object();
        let (k, unified) = (obj_str(c, "type"), obj_str(c, "unified_diff"));
        CodexChange {
            path: path.clone(),
            kind: if k.is_empty() { "update" } else { k }.into(),
            diff: if unified.is_empty() { obj_str(c, "content") } else { unified }.into(),
            move_path: obj_str(c, "move_path").into(),
        }
    }).collect()
}

fn hunks_of(change: &CodexChange) -> String {
    let norm = change.diff.replace("\r\n", "\n");
    let text = norm.strip_suffix('\n').unwrap_or(&norm);
    if text.is_empty() || text.starts_with("@@ ") || text.contains("\n@@ ") { return text.into(); }
    let lines: Vec<&str> = text.split('\n').collect();
    match change.kind.as_str() {
        "add" => format!("@@ -0,0 +1,{} @@\n{}", lines.len(), lines.iter().map(|l| format!("+{l}")).collect::<Vec<_>>().join("\n")),
        "delete" => format!("@@ -1,{} +0,0 @@\n{}", lines.len(), lines.iter().map(|l| format!("-{l}")).collect::<Vec<_>>().join("\n")),
        _ => text.into(),
    }
}

fn codex_diff_opt(changes: Option<&Value>) -> String {
    codex_changes_opt(changes).iter().filter_map(|c| {
        let body = hunks_of(c);
        if body.is_empty() { return None; }
        if body.starts_with("diff --git ") || body.starts_with("--- ") { return Some(body); }
        let target = if c.move_path.is_empty() { c.path.as_str() } else { c.move_path.as_str() };
        let from = if c.kind == "add" { "/dev/null".into() } else { format!("a/{}", c.path) };
        let to = if c.kind == "delete" { "/dev/null".into() } else { format!("b/{target}") };
        Some(format!("diff --git a/{} b/{target}\n--- {from}\n+++ {to}\n{body}", c.path))
    }).collect::<Vec<_>>().join("\n")
}

pub fn codex_diff(changes: &Value) -> String { codex_diff_opt(Some(changes)) }

pub struct CodexTool { pub name: String, pub args: Map<String, Value> }
pub struct CodexToolEnd { pub result: Value, pub is_error: bool }

fn args_of(v: Option<&Value>) -> Map<String, Value> {
    match v {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(other) => Map::from_iter([("arguments".into(), other.clone())]),
    }
}

fn tool_of(item: Option<&Map<String, Value>>) -> Option<CodexTool> {
    let item = item?;
    let opt = Some(item);
    let mut args = Map::new();
    let name = match obj_str(opt, "type") {
        "commandExecution" => {
            args.insert("command".into(), Value::String(codex_command_line_opt(item.get("command"))));
            let cwd = obj_str(opt, "cwd");
            if !cwd.is_empty() { args.insert("cwd".into(), Value::String(cwd.into())); }
            "Bash".into()
        }
        "fileChange" => {
            let paths: Vec<String> = codex_changes_opt(item.get("changes")).into_iter().map(|c| c.path).collect();
            args.insert("path".into(), Value::String(paths.first().cloned().unwrap_or_default()));
            if paths.len() > 1 { args.insert("paths".into(), Value::Array(paths.into_iter().map(Value::String).collect())); }
            "Edit".into()
        }
        "mcpToolCall" => {
            let (server, tool) = (obj_str(opt, "server"), obj_str(opt, "tool"));
            args = args_of(item.get("arguments"));
            if server.is_empty() { tool.into() } else { format!("{server}.{tool}") }
        }
        "dynamicToolCall" => {
            args = args_of(item.get("arguments"));
            match obj_str(opt, "tool") { "" => "tool".into(), t => t.into() }
        }
        "collabAgentToolCall" => {
            let (tool, model) = (obj_str(opt, "tool"), obj_str(opt, "model"));
            args.insert("description".into(), Value::String(tool.into()));
            args.insert("prompt".into(), Value::String(obj_str(opt, "prompt").into()));
            if !model.is_empty() { args.insert("model".into(), Value::String(model.into())); }
            args.insert("subagent_type".into(), Value::String(tool.into()));
            "Agent".into()
        }
        "webSearch" => {
            let action = obj_get(opt, "action").and_then(Value::as_object);
            let q = match obj_str(opt, "query") { "" => obj_str(action, "query"), s => s };
            let (url, pat) = (obj_str(action, "url"), obj_str(action, "pattern"));
            if url.is_empty() || !q.is_empty() { args.insert("query".into(), Value::String(q.into())); }
            if !url.is_empty() { args.insert("url".into(), Value::String(url.into())); }
            if !url.is_empty() && !pat.is_empty() { args.insert("pattern".into(), Value::String(pat.into())); }
            "WebSearch".into()
        }
        "imageView" => {
            args.insert("path".into(), Value::String(file_path(item.get("path"))));
            "Read".into()
        }
        "imageGeneration" => {
            args.insert("prompt".into(), Value::String(obj_str(opt, "revisedPrompt").into()));
            "ImageGeneration".into()
        }
        _ => return None,
    };
    Some(CodexTool { name, args })
}

pub fn codex_tool_of(item: &Value) -> Option<CodexTool> { tool_of(item.as_object()) }
pub fn codex_tool_end_of(item: &Value, live: &str) -> CodexToolEnd { tool_end_of(item.as_object(), live) }

fn format_number(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{}", v as i64) } else { format!("{v}") }
}

fn tool_end_of(item: Option<&Map<String, Value>>, live: &str) -> CodexToolEnd {
    let Some(item) = item else { return CodexToolEnd { result: Value::String(String::new()), is_error: false }; };
    let opt = Some(item);
    let status = obj_str(opt, "status");
    let (declined, failed) = (status == "declined", status == "failed" || status == "declined");
    match obj_str(opt, "type") {
        "commandExecution" => {
            let exit = item.get("exitCode").and_then(Value::as_f64).filter(|v| v.is_finite());
            let output = item.get("aggregatedOutput").and_then(Value::as_str).unwrap_or(live);
            let text = if !output.is_empty() { output.to_string() }
                else if declined { "The command was declined.".into() }
                else if let Some(code) = exit.filter(|e| *e != 0.0) { format!("Exited with code {}.", format_number(code)) }
                else { String::new() };
            CodexToolEnd { result: Value::String(text), is_error: failed || exit.is_some_and(|e| e != 0.0) }
        }
        "fileChange" => {
            let (changes, diff) = (codex_changes_opt(item.get("changes")), codex_diff_opt(item.get("changes")));
            let text = if declined { "The edit was declined.".into() }
                else if status == "failed" { "The edit failed.".into() }
                else { changes.iter().map(|c| c.path.as_str()).collect::<Vec<_>>().join("\n") };
            let mut result = Map::from_iter([("content".into(), json!([{"type": "text", "text": text}]))]);
            if !diff.is_empty() { result.insert("details".into(), json!({"diff": diff})); }
            CodexToolEnd { result: Value::Object(result), is_error: failed }
        }
        "mcpToolCall" => {
            let err = error_text(item.get("error"));
            if !err.is_empty() { return CodexToolEnd { result: Value::String(err), is_error: true }; }
            let res = item.get("result").and_then(Value::as_object);
            let is_error = failed || obj_get(res, "isError").and_then(Value::as_bool) == Some(true);
            CodexToolEnd { result: json!({"content": obj_list(res, "content")}), is_error }
        }
        "dynamicToolCall" => {
            let text = obj_list(opt, "contentItems").iter().filter_map(|e| {
                let p = e.as_object();
                match obj_str(p, "type") {
                    "inputText" => Some(obj_str(p, "text").to_string()).filter(|s| !s.is_empty()),
                    "inputImage" => Some(format!("[image] {}", obj_str(p, "imageUrl"))),
                    _ => None,
                }
            }).collect::<Vec<_>>().join("\n");
            let is_error = failed || item.get("success").and_then(Value::as_bool) == Some(false);
            CodexToolEnd { result: Value::String(text), is_error }
        }
        "collabAgentToolCall" => {
            let states = item.get("agentsStates").and_then(Value::as_object).map(|m| {
                m.iter().map(|(id, v)| {
                    let s = v.as_object();
                    let st = match obj_str(s, "status") { "" => "unknown", x => x };
                    let msg = obj_str(s, "message");
                    if msg.is_empty() { format!("{id}: {st}") } else { format!("{id}: {st} — {msg}") }
                }).collect::<Vec<_>>().join("\n")
            }).unwrap_or_default();
            CodexToolEnd { result: Value::String(states), is_error: failed }
        }
        "imageGeneration" => {
            let saved = obj_str(opt, "savedPath");
            let text = if saved.is_empty() { obj_str(opt, "revisedPrompt") } else { saved };
            let is_error = failed || item.get("failure").is_some_and(|f| !f.is_null());
            CodexToolEnd { result: Value::String(text.into()), is_error }
        }
        _ => CodexToolEnd { result: Value::String(String::new()), is_error: failed },
    }
}

pub fn codex_usage(last: &Value, window: f64) -> Option<ChatUsage> {
    let u = last.as_object();
    let (input, cache_read, cache_write, output, total) = (
        num_of(obj_get(u, "inputTokens")),
        num_of(obj_get(u, "cachedInputTokens")),
        num_of(obj_get(u, "cacheWriteInputTokens")),
        num_of(obj_get(u, "outputTokens")),
        num_of(obj_get(u, "totalTokens")),
    );
    let context = if total != 0.0 { total } else { input + output };
    if context <= 0.0 { return None; }
    let fresh = (input - cache_read - cache_write).max(0.0);
    Some(ChatUsage {
        context,
        window,
        percent: if window > 0.0 { ((context / window) * 100.0).round().min(100.0) } else { 0.0 },
        input: fresh,
        output,
        cache_read,
        cache_write,
        tps: None,
        cache_hit_rate: cache_hit_rate(fresh, cache_read, cache_write),
        estimated: None,
    })
}

pub fn codex_rollout_usage(jsonl: &str) -> Option<ChatUsage> {
    for line in jsonl.split('\n').rev() {
        if !line.contains("\"token_count\"") { continue; }
        let Ok(parsed) = serde_json::from_str::<Value>(line) else { continue; };
        let Some(entry) = parsed.as_object() else { continue; };
        let payload = entry.get("payload").and_then(Value::as_object);
        if obj_str(Some(entry), "type") != "event_msg" || obj_str(payload, "type") != "token_count" { continue; }
        let info = obj_get(payload, "info").and_then(Value::as_object);
        let last = obj_get(info, "last_token_usage").and_then(Value::as_object);
        let usage = codex_usage(&json!({
            "inputTokens": obj_get(last, "input_tokens"),
            "cachedInputTokens": obj_get(last, "cached_input_tokens"),
            "cacheWriteInputTokens": obj_get(last, "cache_write_input_tokens"),
            "outputTokens": obj_get(last, "output_tokens"),
            "totalTokens": obj_get(last, "total_tokens"),
        }), obj_num(info, "model_context_window"));
        if usage.is_some() { return usage; }
    }
    None
}

fn data_image(url: &str) -> Option<Value> {
    let (mime, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
    if mime.is_empty() || mime.contains([',', ';']) || data.is_empty() { return None; }
    Some(json!({"type": "image", "mimeType": mime, "data": data}))
}

const PREAMBLES: &[&str] = &[
    "<environment_context", "<user_instructions", "<recommended_plugins", "<INSTRUCTIONS",
    "<developer_instructions", "<permissions instructions", "# AGENTS.md instructions",
];

fn user_content(content: Option<&Value>) -> Vec<Value> {
    let Some(entries) = content.and_then(Value::as_array) else { return Vec::new(); };
    entries.iter().filter_map(|e| {
        let p = e.as_object();
        match obj_str(p, "type") {
            "text" => {
                let t = obj_str(p, "text");
                let head = t.trim_start();
                (!t.is_empty() && !PREAMBLES.iter().any(|pre| head.starts_with(pre)))
                    .then(|| json!({"type": "text", "text": t}))
            }
            "image" => {
                let u = obj_str(p, "url");
                data_image(if u.is_empty() { obj_str(p, "image_url") } else { u })
            }
            _ => None,
        }
    }).collect()
}

/// Extract visible user text and image attachments from a Codex `userMessage` item,
/// stripping system preambles such as `<environment_context>` and `# AGENTS.md instructions`.
pub fn codex_user_message_parts(item: &Value) -> (String, Vec<ChatImage>) {
    let blocks = user_content(item.get("content"));
    if !blocks.is_empty() {
        let mut text = String::new();
        let mut images = Vec::new();
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str) {
                        text.push_str(t);
                    }
                }
                Some("image") => {
                    if let Some(data) = block.get("data").and_then(Value::as_str) {
                        let mime = block
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .unwrap_or("image/png");
                        images.push(ChatImage::new(data, mime));
                    }
                }
                _ => {}
            }
        }
        return (text, images);
    }
    let fallback = item.get("text").and_then(Value::as_str).unwrap_or("");
    let head = fallback.trim_start();
    if fallback.is_empty() || PREAMBLES.iter().any(|pre| head.starts_with(pre)) {
        (String::new(), Vec::new())
    } else {
        (fallback.to_string(), Vec::new())
    }
}
fn entry_of(item: Option<&Map<String, Value>>) -> String {
    ["clientId", "client_id", "id"].iter()
        .map(|k| obj_str(item, k))
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

fn item_records(item: Option<&Map<String, Value>>, ts: f64, model: Option<&ChatRowModel>) -> Vec<JournalRecord> {
    let Some(item) = item else { return Vec::new(); };
    let opt = Some(item);
    let id = obj_str(opt, "id");
    match obj_str(opt, "type") {
        "userMessage" => {
            let content = user_content(item.get("content"));
            if content.is_empty() { Vec::new() } else {
                vec![JournalRecord::new("message").with("ts", ts).with("messageId", entry_of(opt))
                    .with("message", json!({"role": "user", "content": content}))]
            }
        }
        "agentMessage" | "plan" => {
            let text = obj_str(opt, "text");
            if text.is_empty() { Vec::new() } else {
                let mut rec = JournalRecord::new("message").with("ts", ts).with("messageId", id.to_string());
                rec.fields.insert("message".into(), json!({"role": "assistant", "content": [{"type": "text", "text": text}]}));
                if let Some(m) = model.and_then(|m| serde_json::to_value(m).ok()) { rec.fields.insert("model".into(), m); }
                vec![rec]
            }
        }
        "reasoning" => {
            let mut out = Vec::new();
            let blocks = obj_list(opt, "summary").iter().enumerate().map(|(i, v)| (i as i64, str_of(Some(v))))
                .chain(obj_list(opt, "content").iter().enumerate().map(|(i, v)| (1000 + i as i64, str_of(Some(v)))));
            for (block, text) in blocks.filter(|(_, t)| !t.is_empty()) {
                out.push(JournalRecord::new("text_delta").with("ts", ts).with("messageId", id.to_string())
                    .with("channel", "reasoning").with("blockIndex", block).with("delta", text));
                out.push(JournalRecord::new("text_end").with("ts", ts).with("messageId", id.to_string())
                    .with("channel", "reasoning").with("blockIndex", block).with("text", text));
            }
            out
        }
        "contextCompaction" => vec![JournalRecord::new("compaction_end").with("ts", ts).with("summary", "Context compacted")],
        "enteredReviewMode" => {
            let rev = str_of(item.get("review")).trim();
            let text = if rev.is_empty() { "Code review started".into() } else { format!("Code review started · {rev}") };
            vec![JournalRecord::new("notice").with("ts", ts).with("text", text)]
        }
        "exitedReviewMode" => vec![JournalRecord::new("notice").with("ts", ts).with("text", "Code review finished")],
        _ => {
            let Some(tool) = tool_of(opt) else { return Vec::new(); };
            let end = tool_end_of(opt, "");
            vec![
                JournalRecord::new("tool_start").with("ts", ts).with("toolCallId", id.to_string())
                    .with("toolName", tool.name.clone()).with("args", Value::Object(tool.args)),
                JournalRecord::new("tool_end").with("ts", ts).with("toolCallId", id.to_string())
                    .with("toolName", tool.name).with("result", end.result).with("isError", end.is_error),
            ]
        }
    }
}

pub fn codex_history_records(turns: &[Value]) -> Vec<JournalRecord> {
    let mut records = Vec::new();
    for value in turns {
        let turn = value.as_object();
        let model = ChatRowModel::clean(Some("codex"), obj_str(turn, "model")).or_else(|| ChatRowModel::clean(Some("codex"), obj_str(turn, "modelId")));
        let (started, completed) = (obj_num(turn, "startedAt") * 1000.0, obj_num(turn, "completedAt") * 1000.0);
        let ended = if completed != 0.0 { completed } else { started };
        let mut asked = false;
        for entry in obj_list(turn, "items") {
            let item = entry.as_object();
            let is_user = obj_str(item, "type") == "userMessage";
            let is_steer = is_user && asked;
            asked |= is_user;
            let mut item_recs = item_records(item, if is_user { started } else { ended }, model.as_ref());
            if is_steer {
                for rec in &mut item_recs { rec.fields.insert("steer".into(), Value::Bool(true)); }
            }
            records.extend(item_recs);
        }
        if obj_str(turn, "status") == "failed" {
            let msg = error_text(obj_get(turn, "error"));
            let msg = if msg.is_empty() { "The Codex turn failed.".into() } else { msg };
            records.push(JournalRecord::new("error").with("ts", ended).with("message", msg));
        }
        let duration = obj_num(turn, "durationMs");
        if asked && duration > 0.0 {
            records.push(JournalRecord::new("turn_duration").with("ts", ended).with("durationMs", duration));
        }
    }
    records
}

fn put_opt(out: &mut Map<String, Value>, src: Option<&Map<String, Value>>, out_k: &str, in_k: &str) {
    if let Some(v) = obj_get(src, in_k) { out.insert(out_k.into(), v.clone()); }
}
fn put_nullish(out: &mut Map<String, Value>, src: Option<&Map<String, Value>>, out_k: &str, in_k: &str) {
    out.insert(out_k.into(), obj_get(src, in_k).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null));
}

fn rollout_item(item: Option<&Map<String, Value>>) -> Option<Map<String, Value>> {
    let item = item?;
    let opt = Some(item);
    let kind = obj_str(opt, "type");
    let v2 = match kind {
        "UserMessage" => "userMessage", "AgentMessage" => "agentMessage", "Plan" => "plan",
        "Reasoning" => "reasoning", "CommandExecution" => "commandExecution", "FileChange" => "fileChange",
        "McpToolCall" => "mcpToolCall", "WebSearch" => "webSearch", "ImageView" => "imageView",
        "ContextCompaction" => "contextCompaction", "EnteredReviewMode" => "enteredReviewMode",
        "ExitedReviewMode" => "exitedReviewMode", _ => return None,
    };
    let mut out = Map::from_iter([("type".into(), Value::String(v2.into()))]);
    put_opt(&mut out, opt, "id", "id");
    match kind {
        "UserMessage" => { put_nullish(&mut out, opt, "clientId", "client_id"); put_opt(&mut out, opt, "content", "content"); }
        "AgentMessage" => {
            let text: String = obj_list(opt, "content").iter().map(|p| obj_str(p.as_object(), "text")).collect();
            out.insert("text".into(), Value::String(text));
        }
        "Plan" => put_opt(&mut out, opt, "text", "text"),
        "Reasoning" => { put_opt(&mut out, opt, "summary", "summary_text"); put_opt(&mut out, opt, "content", "raw_content"); }
        "CommandExecution" => {
            put_opt(&mut out, opt, "command", "command");
            out.insert("cwd".into(), Value::String(file_path(item.get("cwd"))));
            out.insert("status".into(), Value::String(obj_str(opt, "status").to_lowercase()));
            put_nullish(&mut out, opt, "aggregatedOutput", "aggregated_output");
            put_nullish(&mut out, opt, "exitCode", "exit_code");
        }
        "FileChange" => {
            put_opt(&mut out, opt, "changes", "changes");
            out.insert("status".into(), Value::String(obj_str(opt, "status").to_lowercase()));
        }
        "McpToolCall" => {
            for k in ["server", "tool", "arguments"] { put_opt(&mut out, opt, k, k); }
            out.insert("status".into(), Value::String(obj_str(opt, "status").to_lowercase()));
            put_nullish(&mut out, opt, "result", "result");
            put_nullish(&mut out, opt, "error", "error");
        }
        "WebSearch" => { put_opt(&mut out, opt, "query", "query"); put_nullish(&mut out, opt, "action", "action"); }
        "ImageView" => put_opt(&mut out, opt, "path", "path"),
        "EnteredReviewMode" | "ExitedReviewMode" => put_opt(&mut out, opt, "review", "review"),
        _ => {}
    }
    Some(out)
}

pub fn codex_rollout_records(jsonl: &str) -> Vec<JournalRecord> {
    let (mut records, mut asked, mut model) = (Vec::new(), false, None);
    for line in jsonl.split('\n') {
        if line.trim().is_empty() { continue; }
        let Ok(parsed) = serde_json::from_str::<Value>(line) else { continue; };
        let Some(entry) = parsed.as_object() else { continue; };
        let kind = obj_str(Some(entry), "type");
        let payload = entry.get("payload").and_then(Value::as_object);
        if matches!(kind, "session_meta" | "turn_context") { model = ChatRowModel::clean(Some("codex"), obj_str(payload, "model")).or(model); continue; }
        if kind != "event_msg" { continue; }
        let at = entry.get("timestamp").map(parse_timestamp_ms).unwrap_or(0.0);
        match obj_str(payload, "type") {
            "task_started" => asked = false,
            "item_completed" => {
                let Some(item) = rollout_item(obj_get(payload, "item").and_then(Value::as_object)) else { continue; };
                let is_user = obj_str(Some(&item), "type") == "userMessage";
                let is_steer = is_user && asked;
                asked |= is_user;
                let raw_ts = obj_num(payload, if is_user { "started_at_ms" } else { "completed_at_ms" });
                let mut item_recs = item_records(Some(&item), if raw_ts != 0.0 { raw_ts } else { at }, model.as_ref());
                if is_steer {
                    for rec in &mut item_recs { rec.fields.insert("steer".into(), Value::Bool(true)); }
                }
                records.extend(item_recs);
            }
            "task_complete" => {
                let dur = obj_num(payload, "duration_ms");
                if asked && dur > 0.0 { records.push(JournalRecord::new("turn_duration").with("ts", at).with("durationMs", dur)); }
            }
            "turn_aborted" => records.push(JournalRecord::new("notice").with("ts", at).with("text", "Stopped this turn.")),
            "error" => {
                let msg = match obj_str(payload, "message") { "" => "The Codex turn failed.", s => s };
                records.push(JournalRecord::new("error").with("ts", at).with("message", msg));
            }
            _ => {}
        }
    }
    records
}
#[cfg(test)]
mod tests {
    use super::*;

    fn first<'a>(records: &'a [JournalRecord], kind: &str) -> Vec<&'a JournalRecord> {
        records.iter().filter(|record| record.kind == kind).collect()
    }

    // ------------------------------------------------------------ permissions

    #[test]
    fn manual_asks_before_anything_untrusted() {
        let config = codex_permission_config(ChatPermission::Manual);
        assert_eq!(config.approval_policy, CodexApprovalPolicy::Untrusted);
        assert_eq!(config.sandbox, CodexSandbox::WorkspaceWrite);
    }

    #[test]
    fn manual_cannot_reach_the_network() {
        let config = codex_permission_config(ChatPermission::Manual);
        assert_eq!(
            serde_json::to_value(&config.sandbox_policy).unwrap(),
            json!({
                "type": "workspaceWrite",
                "writableRoots": [],
                "networkAccess": false,
                "excludeTmpdirEnvVar": false,
                "excludeSlashTmp": false
            })
        );
    }

    #[test]
    fn accept_edits_lets_codex_decide_when_to_ask() {
        let config = codex_permission_config(ChatPermission::AcceptEdits);
        assert_eq!(config.approval_policy, CodexApprovalPolicy::OnRequest);
        assert_eq!(config.sandbox, CodexSandbox::WorkspaceWrite);
    }

    #[test]
    fn auto_never_asks_and_keeps_the_network() {
        let config = codex_permission_config(ChatPermission::Auto);
        assert_eq!(config.approval_policy, CodexApprovalPolicy::Never);
        assert!(matches!(
            config.sandbox_policy,
            CodexSandboxPolicy::WorkspaceWrite {
                network_access: true,
                ..
            }
        ));
    }

    #[test]
    fn dont_ask_is_auto_under_another_name() {
        assert_eq!(
            codex_permission_config(ChatPermission::DontAsk),
            codex_permission_config(ChatPermission::Auto)
        );
    }

    #[test]
    fn plan_cannot_write() {
        let config = codex_permission_config(ChatPermission::Plan);
        assert_eq!(config.approval_policy, CodexApprovalPolicy::OnRequest);
        assert_eq!(config.sandbox, CodexSandbox::ReadOnly);
        assert_eq!(
            serde_json::to_value(&config.sandbox_policy).unwrap(),
            json!({"type": "readOnly", "networkAccess": false})
        );
    }

    #[test]
    fn bypass_permissions_is_full_access() {
        let config = codex_permission_config(ChatPermission::BypassPermissions);
        assert_eq!(config.approval_policy, CodexApprovalPolicy::Never);
        assert_eq!(config.sandbox, CodexSandbox::DangerFullAccess);
        assert_eq!(
            serde_json::to_value(&config.sandbox_policy).unwrap(),
            json!({"type": "dangerFullAccess"})
        );
    }

    // ------------------------------------------------------------ model catalog

    fn catalog_rows() -> Value {
        json!([
            {
                "id": "gpt-5.1-codex",
                "model": "gpt-5.1-codex",
                "displayName": "GPT-5.1 Codex",
                "isDefault": true,
                "defaultReasoningEffort": "medium",
                "supportedReasoningEfforts": [
                    {"reasoningEffort": "low"},
                    {"reasoningEffort": "medium"},
                    {"reasoningEffort": "high"}
                ]
            },
            {"id": "gpt-5.1", "model": "gpt-5.1", "displayName": "GPT-5.1"},
            {"id": "internal-preview", "model": "internal-preview", "displayName": "Preview", "hidden": true}
        ])
    }

    #[test]
    fn picker_rows_claim_the_codex_provider() {
        let catalog = codex_models_from_response(&json!({"data": catalog_rows()}), None);
        assert!(catalog.models.iter().all(|model| model.provider == "codex"));
    }

    #[test]
    fn a_hidden_model_stays_out_of_the_picker() {
        let catalog = codex_models_from_response(&json!({"data": catalog_rows()}), None);
        let ids: Vec<&str> = catalog.models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, vec!["gpt-5.1-codex", "gpt-5.1"]);
    }

    #[test]
    fn a_hidden_model_the_thread_runs_is_still_listed() {
        let catalog = codex_models_from_response(&json!({"data": catalog_rows()}), Some("internal-preview"));
        assert!(catalog.models.iter().any(|model| model.id == "internal-preview"));
    }

    #[test]
    fn efforts_are_kept_per_model() {
        let catalog = codex_models_from_response(&json!({"data": catalog_rows()}), None);
        assert_eq!(
            catalog.efforts.get("gpt-5.1-codex"),
            Some(&vec!["low".to_string(), "medium".to_string(), "high".to_string()])
        );
    }

    #[test]
    fn a_model_that_names_no_efforts_has_none() {
        let catalog = codex_models_from_response(&json!({"data": catalog_rows()}), None);
        assert_eq!(catalog.efforts.get("gpt-5.1"), None);
    }

    #[test]
    fn the_model_default_effort_is_remembered() {
        let catalog = codex_models_from_response(&json!({"data": catalog_rows()}), None);
        assert_eq!(
            catalog.default_efforts.get("gpt-5.1-codex").map(String::as_str),
            Some("medium")
        );
        assert_eq!(catalog.default_efforts.len(), 1);
    }

    #[test]
    fn the_catalog_names_its_default_model() {
        let catalog = codex_models_from_response(&json!({"data": catalog_rows()}), None);
        assert_eq!(catalog.default_model.as_deref(), Some("gpt-5.1-codex"));
    }

    #[test]
    fn a_catalog_with_no_default_says_so() {
        let rows = catalog_rows();
        let only_second = json!([rows.as_array().unwrap()[1].clone()]);
        assert_eq!(
            codex_models_from_response(&only_second, None).default_model,
            None
        );
    }

    #[test]
    fn bare_rows_are_the_same_catalog_as_a_page() {
        let rows = catalog_rows();
        assert_eq!(
            codex_models_from_response(&rows, None),
            codex_models_from_response(&json!({"data": rows}), None)
        );
    }

    #[test]
    fn the_effort_list_rides_on_the_picker_row() {
        let catalog = codex_models_from_response(&json!({"data": catalog_rows()}), None);
        assert_eq!(
            catalog.models[0].effort_levels,
            Some(vec!["low".to_string(), "medium".to_string(), "high".to_string()])
        );
    }

    #[test]
    fn a_custom_active_model_outside_model_list_is_prepended() {
        let with_custom = codex_models_from_response(&json!({"data": catalog_rows()}), Some("gpt-6.2-sol"));
        assert_eq!(with_custom.models[0].id, "gpt-6.2-sol");
        assert_eq!(with_custom.models[0].provider, "codex");
    }

    // ----------------------------------------------------------- thread history

    fn turns() -> Value {
        json!([
            {
                "id": "turn-1",
                "status": "completed",
                "startedAt": 1_000,
                "completedAt": 1_010,
                "durationMs": 10_000,
                "items": [
                    {"id": "u1", "type": "userMessage", "clientId": "client-1", "content": [{"type": "text", "text": "look at package.json"}]},
                    {"id": "r1", "type": "reasoning", "summary": ["List the directory first."], "content": []},
                    {
                        "id": "c1",
                        "type": "commandExecution",
                        "command": ["pwsh", "-Command", "Get-ChildItem"],
                        "cwd": "C:\\Users\\alice\\projects\\x",
                        "status": "completed",
                        "aggregatedOutput": "src\npackage.json",
                        "exitCode": 0
                    },
                    {
                        "id": "f1",
                        "type": "fileChange",
                        "status": "completed",
                        "changes": [{"path": "src/a.ts", "kind": {"type": "update"}, "diff": "@@ -1 +1 @@\n-old\n+new"}]
                    },
                    {"id": "m1", "type": "mcpToolCall", "server": "codegraph", "tool": "search", "status": "completed", "result": {"content": []}},
                    {"id": "d1", "type": "dynamicToolCall", "tool": "myTool", "status": "completed", "contentItems": [{"type": "inputText", "text": "ok"}]},
                    {
                        "id": "a1",
                        "type": "collabAgentToolCall",
                        "tool": "spawnAgent",
                        "prompt": "find the tests",
                        "status": "completed",
                        "agentsStates": {"agent1": {"status": "completed", "message": "done"}}
                    },
                    {"id": "w1", "type": "webSearch", "query": "xterm 6 api", "action": {"type": "search", "query": "xterm 6 api"}},
                    {"id": "i1", "type": "imageView", "path": "C:\\shots\\a.png"},
                    {"id": "p1", "type": "plan", "text": "1. read, 2. write"},
                    {"id": "x1", "type": "contextCompaction"},
                    {"id": "e1", "type": "enteredReviewMode", "review": "uncommitted changes"},
                    {"id": "e2", "type": "exitedReviewMode", "review": "uncommitted changes"},
                    {"id": "g1", "type": "agentMessage", "text": "There are two files."}
                ]
            },
            {
                "id": "turn-2",
                "status": "failed",
                "startedAt": 1_020,
                "completedAt": 1_030,
                "error": {"message": "stream disconnected"},
                "items": [{"id": "u2", "type": "userMessage", "content": [{"type": "text", "text": "try again"}]}]
            }
        ])
    }

    fn history_records() -> Vec<JournalRecord> {
        let turns = turns();
        codex_history_records(turns.as_array().unwrap())
    }

    #[test]
    fn a_thread_turn_opens_with_the_message_the_reader_typed() {
        let records = history_records();
        let messages = first(&records, "message");
        let user = messages
            .iter()
            .find(|record| {
                record
                    .get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(Value::as_str)
                    == Some("user")
            })
            .unwrap();
        assert_eq!(
            user.get("message"),
            Some(&json!({"role": "user", "content": [{"type": "text", "text": "look at package.json"}]}))
        );
    }

    #[test]
    fn a_user_row_keeps_the_id_the_client_sent_it_under() {
        let records = history_records();
        assert_eq!(first(&records, "message")[0].str_field("messageId"), "client-1");
    }

    #[test]
    fn a_user_row_is_stamped_when_its_turn_started() {
        let records = history_records();
        assert_eq!(first(&records, "message")[0].num_field("ts"), Some(1_000_000.0));
    }

    #[test]
    fn reasoning_is_a_block_of_its_own_not_an_empty_reply() {
        let records = history_records();
        let reasoning: Vec<(i64, &str)> = first(&records, "text_end")
            .iter()
            .filter(|record| record.str_field("channel") == "reasoning")
            .map(|record| (record.num_field("blockIndex").unwrap() as i64, record.str_field("text")))
            .collect();
        assert_eq!(reasoning, vec![(0, "List the directory first.")]);
    }

    #[test]
    fn a_finished_command_is_a_bash_row() {
        let records = history_records();
        let start = first(&records, "tool_start")
            .into_iter()
            .find(|record| record.str_field("toolCallId") == "c1")
            .unwrap();
        assert_eq!(start.str_field("toolName"), "Bash");
        assert_eq!(
            start.get("args"),
            Some(&json!({"command": "Get-ChildItem", "cwd": "C:\\Users\\alice\\projects\\x"}))
        );
    }

    #[test]
    fn a_command_row_carries_what_it_printed() {
        let records = history_records();
        let end = first(&records, "tool_end")
            .into_iter()
            .find(|record| record.str_field("toolCallId") == "c1")
            .unwrap();
        assert_eq!(end.get("result"), Some(&json!("src\npackage.json")));
        assert_eq!(end.bool_field("isError"), Some(false));
    }

    #[test]
    fn an_edit_is_an_edit_row_with_a_unified_diff() {
        let records = history_records();
        let end = first(&records, "tool_end")
            .into_iter()
            .find(|record| record.str_field("toolCallId") == "f1")
            .unwrap();
        let result = end.get("result").unwrap();
        assert_eq!(
            result.get("details").and_then(|d| d.get("diff")),
            Some(&json!([
                "diff --git a/src/a.ts b/src/a.ts",
                "--- a/src/a.ts",
                "+++ b/src/a.ts",
                "@@ -1 +1 @@",
                "-old",
                "+new"
            ]
            .join("\n")))
        );
    }

    #[test]
    fn an_mcp_call_is_named_server_tool() {
        let records = history_records();
        assert!(first(&records, "tool_start")
            .iter()
            .any(|record| record.str_field("toolName") == "codegraph.search"));
    }

    #[test]
    fn a_dynamic_tool_keeps_its_own_name() {
        let records = history_records();
        assert!(first(&records, "tool_start")
            .iter()
            .any(|record| record.str_field("toolName") == "myTool"));
    }

    #[test]
    fn a_sub_agent_call_is_an_agent_row() {
        let records = history_records();
        let start = first(&records, "tool_start")
            .into_iter()
            .find(|record| record.str_field("toolCallId") == "a1")
            .unwrap();
        assert_eq!(start.str_field("toolName"), "Agent");
        assert_eq!(
            start.get("args"),
            Some(&json!({"description": "spawnAgent", "prompt": "find the tests", "subagent_type": "spawnAgent"}))
        );
    }

    #[test]
    fn a_web_search_is_a_web_search_row() {
        let records = history_records();
        let start = first(&records, "tool_start")
            .into_iter()
            .find(|record| record.str_field("toolCallId") == "w1")
            .unwrap();
        assert_eq!(start.str_field("toolName"), "WebSearch");
        assert_eq!(start.get("args"), Some(&json!({"query": "xterm 6 api"})));
    }

    #[test]
    fn a_viewed_image_is_a_read_row() {
        let records = history_records();
        let start = first(&records, "tool_start")
            .into_iter()
            .find(|record| record.str_field("toolCallId") == "i1")
            .unwrap();
        assert_eq!(start.str_field("toolName"), "Read");
        assert_eq!(
            start.get("args"),
            Some(&json!({"path": "C:\\shots\\a.png"}))
        );
    }

    #[test]
    fn a_plan_is_drawn_as_the_reply_it_is() {
        let records = history_records();
        assert!(first(&records, "message").iter().any(|record| {
            record.str_field("messageId") == "p1"
                && record
                    .get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(Value::as_str)
                    == Some("assistant")
        }));
    }

    #[test]
    fn a_compaction_closes_the_divider() {
        let records = history_records();
        assert_eq!(first(&records, "compaction_end").len(), 1);
    }

    #[test]
    fn a_review_brackets_itself_with_notices() {
        let records = history_records();
        let texts: Vec<&str> = first(&records, "notice")
            .iter()
            .map(|record| record.str_field("text"))
            .collect();
        assert_eq!(
            texts,
            vec!["Code review started · uncommitted changes", "Code review finished"]
        );
    }

    #[test]
    fn a_failed_turn_says_why() {
        let records = history_records();
        assert_eq!(
            first(&records, "error")[0].get("message"),
            Some(&json!("stream disconnected"))
        );
    }

    #[test]
    fn a_turn_that_asked_the_question_reports_its_length() {
        let records = history_records();
        let durations: Vec<f64> = first(&records, "turn_duration")
            .iter()
            .map(|record| record.num_field("durationMs").unwrap())
            .collect();
        assert_eq!(durations, vec![10_000.0]);
    }

    #[test]
    fn an_empty_turn_draws_nothing() {
        assert!(codex_history_records(&[json!({
            "id": "t",
            "status": "completed",
            "items": []
        })])
        .is_empty());
    }

    // --------------------------------------------------------------- rollouts

    fn rollout_jsonl() -> String {
        let rollout = json!([
            {"timestamp": "2026-11-25T01:00:00.000Z", "type": "session_meta", "payload": {"id": "thread-1", "cwd": "G:\\work"}},
            {
                "timestamp": "2026-11-25T01:00:01.000Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{"type": "input_text", "text": "<environment_context>\n<cwd>G:\\work</cwd>\n</environment_context>"}]
                }
            },
            {
                "timestamp": "2026-11-25T01:00:02.000Z",
                "type": "response_item",
                "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "# AGENTS.md instructions for G:\\work"}]}
            },
            {"timestamp": "2026-11-25T01:00:03.000Z", "type": "event_msg", "payload": {"type": "task_started", "turn_id": "turn-1"}},
            {
                "timestamp": "2026-11-25T01:00:04.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "item_completed",
                    "started_at_ms": 1_700_000_000_000u64,
                    "completed_at_ms": 1_700_000_000_100u64,
                    "item": {
                        "type": "UserMessage",
                        "id": "u1",
                        "client_id": "client-1",
                        "content": [
                            {"type": "text", "text": "<recommended_plugins>\n- graph\n</recommended_plugins>"},
                            {"type": "text", "text": "why is the app slow"}
                        ]
                    }
                }
            },
            {
                "timestamp": "2026-11-25T01:00:05.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "item_completed",
                    "completed_at_ms": 1_700_000_000_200u64,
                    "item": {
                        "type": "CommandExecution",
                        "id": "c1",
                        "command": ["pwsh", "-Command", "npm test"],
                        "cwd": "G:\\work",
                        "status": "Completed",
                        "aggregated_output": "all green",
                        "exit_code": 0
                    }
                }
            },
            {
                "timestamp": "2026-11-25T01:00:06.000Z",
                "type": "event_msg",
                "payload": {
                    "type": "item_completed",
                    "completed_at_ms": 1_700_000_000_300u64,
                    "item": {"type": "AgentMessage", "id": "a1", "content": [{"type": "text", "text": "The tests pass."}]}
                }
            },
            {"timestamp": "2026-11-25T01:00:07.000Z", "type": "event_msg", "payload": {"type": "task_complete", "duration_ms": 4_000}},
            {"timestamp": "2026-11-25T01:00:08.000Z", "type": "event_msg", "payload": {"type": "turn_aborted"}}
        ]);
        rollout
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n{broken tail"
    }

    fn rollout_records() -> Vec<JournalRecord> {
        codex_rollout_records(&rollout_jsonl())
    }

    #[test]
    fn a_rollout_reads_its_user_row_once() {
        let records = rollout_records();
        let users: Vec<&JournalRecord> = first(&records, "message")
            .into_iter()
            .filter(|record| {
                record
                    .get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(Value::as_str)
                    == Some("user")
            })
            .collect();
        assert_eq!(users.len(), 1);
    }

    #[test]
    fn a_rollout_keeps_the_row_id_the_client_sent() {
        let records = rollout_records();
        let user = first(&records, "message")
            .into_iter()
            .find(|record| {
                record
                    .get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(Value::as_str)
                    == Some("user")
            })
            .unwrap();
        assert_eq!(user.str_field("messageId"), "client-1");
    }

    #[test]
    fn an_injected_plugin_preamble_is_not_a_row() {
        let records = rollout_records();
        let user = first(&records, "message")
            .into_iter()
            .find(|record| {
                record
                    .get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(Value::as_str)
                    == Some("user")
            })
            .unwrap();
        assert_eq!(
            user.get("message"),
            Some(&json!({"role": "user", "content": [{"type": "text", "text": "why is the app slow"}]}))
        );
    }

    #[test]
    fn response_item_preambles_never_reach_the_transcript() {
        let records = rollout_records();
        assert!(!serde_json::to_string(&records)
            .unwrap()
            .contains("environment_context"));
    }

    #[test]
    fn a_rollout_command_is_a_bash_row() {
        let records = rollout_records();
        let end = first(&records, "tool_end")
            .into_iter()
            .find(|record| record.str_field("toolCallId") == "c1")
            .unwrap();
        assert_eq!(end.get("result"), Some(&json!("all green")));
    }

    #[test]
    fn a_rollout_reply_is_the_assistant_message() {
        let records = rollout_records();
        assert!(first(&records, "message").iter().any(|record| {
            record
                .get("message")
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                == Some("assistant")
                && record.str_field("messageId") == "a1"
        }));
    }

    #[test]
    fn a_rollout_turn_ending_reports_its_length() {
        let records = rollout_records();
        let durations: Vec<f64> = first(&records, "turn_duration")
            .iter()
            .map(|record| record.num_field("durationMs").unwrap())
            .collect();
        assert_eq!(durations, vec![4_000.0]);
    }

    #[test]
    fn a_rollout_stopped_turn_is_a_notice() {
        let records = rollout_records();
        let texts: Vec<&str> = first(&records, "notice")
            .iter()
            .map(|record| record.str_field("text"))
            .collect();
        assert_eq!(texts, vec!["Stopped this turn."]);
    }

    #[test]
    fn a_half_written_line_costs_one_record_not_the_file() {
        assert!(rollout_records().len() >= 4);
    }

    // ------------------------------------------------------------ rollout usage

    fn usage_jsonl() -> String {
        let lines = [
            json!({
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {"input_tokens": 9_000, "cached_input_tokens": 0, "output_tokens": 400, "total_tokens": 9_400},
                        "last_token_usage": {"input_tokens": 1_000, "cached_input_tokens": 200, "output_tokens": 100, "total_tokens": 1_100},
                        "model_context_window": 272_000
                    }
                }
            }),
            json!({
                "type": "event_msg",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {"input_tokens": 30_000, "cached_input_tokens": 0, "output_tokens": 3_000, "total_tokens": 33_000},
                        "last_token_usage": {"input_tokens": 20_000, "cached_input_tokens": 15_000, "output_tokens": 2_000, "total_tokens": 22_000},
                        "model_context_window": 272_000
                    }
                }
            }),
            json!({"type": "event_msg", "payload": {"type": "token_count", "info": null}}),
        ];
        lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_last_token_count_is_the_reading() {
        let usage = codex_rollout_usage(&usage_jsonl()).unwrap();
        assert_eq!(usage.context, 22_000.0);
        assert_eq!(usage.window, 272_000.0);
        assert_eq!(usage.percent, 8.0);
        assert_eq!(usage.input, 5_000.0);
        assert_eq!(usage.cache_read, 15_000.0);
        assert_eq!(usage.cache_hit_rate, Some(75.0));
    }

    #[test]
    fn a_rollout_with_no_token_count_has_no_reading() {
        assert_eq!(
            codex_rollout_usage(r#"{"type":"event_msg","payload":{"type":"task_started"}}"#),
            None
        );
    }

    #[test]
    fn codex_usage_derives_fresh_input_and_cache_hit_rate() {
        let usage = codex_usage(
            &json!({
                "inputTokens": 1000,
                "cachedInputTokens": 200,
                "cacheWriteInputTokens": 50,
                "outputTokens": 100,
                "totalTokens": 1300
            }),
            2600.0,
        )
        .unwrap();
        assert_eq!(usage.context, 1300.0);
        assert_eq!(usage.percent, 50.0);
        assert_eq!(usage.input, 750.0);
        assert_eq!(usage.cache_hit_rate, Some(20.0));
    }

    #[test]
    fn codex_usage_falls_back_to_input_plus_output_and_zero_window() {
        let usage = codex_usage(&json!({"inputTokens": 10, "outputTokens": 5}), 0.0).unwrap();
        assert_eq!(usage.context, 15.0);
        assert_eq!(usage.percent, 0.0);
        assert_eq!(codex_usage(&json!({}), 1000.0), None);
    }

    // -------------------------------------------------------------- diff

    #[test]
    fn a_diff_that_already_carries_headers_is_not_wrapped_twice() {
        assert_eq!(
            codex_diff(&json!([{
                "path": "src/a.ts",
                "kind": {"type": "update"},
                "diff": "diff --git a/src/a.ts b/src/a.ts\n@@ -1 +1 @@\n-a\n+b"
            }])),
            "diff --git a/src/a.ts b/src/a.ts\n@@ -1 +1 @@\n-a\n+b"
        );
    }

    #[test]
    fn an_added_file_diffs_against_dev_null() {
        assert!(codex_diff(&json!([{
            "path": "src/b.ts",
            "kind": {"type": "add"},
            "diff": "@@ -0,0 +1 @@\n+new"
        }]))
        .contains("--- /dev/null"));
    }

    #[test]
    fn an_added_file_without_hunks_becomes_a_whole_file_hunk() {
        let diff = codex_diff(&json!([{
            "path": "src/new.ts",
            "kind": {"type": "add"},
            "diff": "line one\nline two"
        }]));
        assert_eq!(
            diff,
            [
                "diff --git a/src/new.ts b/src/new.ts",
                "--- /dev/null",
                "+++ b/src/new.ts",
                "@@ -0,0 +1,2 @@",
                "+line one",
                "+line two"
            ]
            .join("\n")
        );
    }

    // ------------------------------------------------------ skills and commands

    #[test]
    fn codex_skills_reads_short_descriptions_and_dedupes() {
        let result = json!({
            "data": [{
                "skills": [
                    {"name": "alpha", "shortDescription": "short", "description": "long", "path": "p"},
                    {"name": "alpha", "description": "dup", "path": "q"},
                    {"name": "beta", "description": "desc", "path": "p2"},
                    {"name": "gamma", "enabled": false, "path": "p3"},
                    {"path": "no-name"}
                ]
            }]
        });
        let skills = codex_skills(&result);
        assert_eq!(
            skills,
            vec![
                CodexSkill {
                    name: "alpha".into(),
                    description: "short".into(),
                    path: "p".into()
                },
                CodexSkill {
                    name: "beta".into(),
                    description: "desc".into(),
                    path: "p2".into()
                }
            ]
        );
        assert!(codex_skills(&json!({})).is_empty());
    }

    #[test]
    fn codex_commands_put_builtins_first_and_skip_shadowed_skills() {
        let commands = codex_commands(&[
            CodexSkill {
                name: "clear".into(),
                description: "shadow".into(),
                path: "p".into(),
            },
            CodexSkill {
                name: "deploy".into(),
                description: "ship it".into(),
                path: "p2".into(),
            },
        ]);
        let names: Vec<&str> = commands.iter().map(|command| command.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["resume", "clear", "new", "compact", "review", "fork", "deploy"]
        );
        let review = commands.iter().find(|command| command.name == "review").unwrap();
        assert_eq!(review.argument_hint.as_deref(), Some("[instructions]"));
        let deploy = commands.last().unwrap();
        assert_eq!(deploy.source, "skill");
        assert_eq!(deploy.description, "ship it");
    }

    // ---------------------------------------------------------- command line

    #[test]
    fn command_line_unwraps_powershell_with_single_quotes() {
        assert_eq!(
            codex_command_line(&json!("\"C:\\Program Files\\PowerShell\\7\\pwsh.exe\" -Command 'npm test'")),
            "npm test"
        );
    }

    #[test]
    fn command_line_unwraps_extra_flags_and_double_quotes() {
        assert_eq!(
            codex_command_line(&json!("pwsh -NoProfile -Command \"say \\\"hi\\\"\"")),
            "say \"hi\""
        );
        assert_eq!(codex_command_line(&json!("pwsh -Command 'it''s'")), "it's");
    }

    #[test]
    fn command_line_unwraps_argv_shell_commands() {
        assert_eq!(
            codex_command_line(&json!(["pwsh", "-Command", "npm test"])),
            "npm test"
        );
    }

    #[test]
    fn command_line_quotes_spaces_in_non_shell_argv() {
        assert_eq!(
            codex_command_line(&json!(["echo", "a b"])),
            "echo \"a b\""
        );
        assert_eq!(codex_command_line(&json!(["rg", "needle"])), "rg needle");
    }

    #[test]
    fn command_line_leaves_non_shell_wrappers_alone() {
        assert_eq!(
            codex_command_line(&json!("notepad C:\\a.txt")),
            "notepad C:\\a.txt"
        );
        assert_eq!(codex_command_line(&json!("")), "");
    }

    #[test]
    fn codex_user_message_parts_extracts_text_images_and_skips_preambles() {
        let item = json!({
            "id": "u1",
            "type": "userMessage",
            "content": [
                { "type": "text", "text": "<environment_context>\n<cwd>/tmp</cwd>\n</environment_context>" },
                { "type": "text", "text": "check this screenshot" },
                { "type": "image", "url": "data:image/png;base64,QUJD" }
            ]
        });
        let (text, images) = codex_user_message_parts(&item);
        assert_eq!(text, "check this screenshot");
        assert_eq!(images, vec![ChatImage::new("QUJD", "image/png")]);

        let fallback = json!({ "id": "u2", "type": "userMessage", "text": "plain steer" });
        let (fb_text, fb_images) = codex_user_message_parts(&fallback);
        assert_eq!(fb_text, "plain steer");
        assert!(fb_images.is_empty());

        let preamble_only = json!({ "id": "u3", "type": "userMessage", "text": "# AGENTS.md instructions" });
        let (pre_text, pre_images) = codex_user_message_parts(&preamble_only);
        assert!(pre_text.is_empty());
        assert!(pre_images.is_empty());
    }

    #[test]
    fn codex_cache_hit_handles_zero_prompt_and_clamps() {
        let no_prompt = codex_usage(
            &json!({"inputTokens": 0, "cachedInputTokens": 0, "cacheWriteInputTokens": 0, "outputTokens": 50, "totalTokens": 100}),
            1000.0,
        )
        .unwrap();
        assert_eq!(no_prompt.cache_hit_rate, None);
        let all_cached = codex_usage(
            &json!({"inputTokens": 500, "cachedInputTokens": 500, "outputTokens": 10, "totalTokens": 510}),
            1000.0,
        )
        .unwrap();
        assert_eq!(all_cached.input, 0.0);
        assert_eq!(all_cached.cache_hit_rate, Some(100.0));
        let cache_and_write = codex_usage(
            &json!({"inputTokens": 1000, "cachedInputTokens": 800, "cacheWriteInputTokens": 100, "outputTokens": 1, "totalTokens": 1001}),
            1000.0,
        )
        .unwrap();
        assert_eq!(cache_and_write.cache_hit_rate, Some(80.0));
    }
}
