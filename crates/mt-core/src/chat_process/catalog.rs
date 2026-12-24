//! One-shot model catalog queries (Pi and Codex model discovery).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::lock::LockOrRecover;

use super::spawn::{agent_command, agent_program, apply_pi_cache_env};
use super::spec::Agent;
use super::wire::{codex_initialize, CODEX_APP_SERVER, CODEX_INITIALIZED};
use super::STDERR_KEEP;

/// How long a one-shot catalog question may take: a cold start plus one answer.
pub(super) const ONE_SHOT_TIMEOUT: Duration = Duration::from_secs(30);

/// Start a throwaway `agent`, write `request`, and read stdout until `answer` recognizes a line. The process tree is gone when this returns; `None` means no line was recognized before the process ended or `ONE_SHOT_TIMEOUT` passed.
pub(super) fn ask_once<T: Send + 'static>(
    agent: Agent,
    args: &[&str],
    request: &str,
    answer: fn(&str) -> Option<T>,
) -> Result<Option<T>, String> {
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut discarded = Vec::new();
    ask_once_in(
        agent,
        args,
        &cwd.to_string_lossy(),
        request,
        answer,
        ONE_SHOT_TIMEOUT,
        &mut discarded,
    )
}

/// [`ask_once`] with the directory, deadline and stderr tail chosen by the caller.
/// Separate knobs keep probes (which explain failures on stderr) distinct from model catalogs.
pub(crate) fn ask_once_in<T: Send + 'static>(
    agent: Agent,
    args: &[&str],
    cwd: &str,
    request: &str,
    answer: fn(&str) -> Option<T>,
    timeout: Duration,
    stderr: &mut Vec<String>,
) -> Result<Option<T>, String> {
    let name = agent.command();
    let program = agent_program(agent)?;
    let args: Vec<String> = args.iter().map(|value| value.to_string()).collect();
    let mut command = agent_command(&program, &args, cwd)?;
    apply_pi_cache_env(&mut command, agent);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to start {name} ({program}): {e}"))?;

    // `agent_command` starts a `cmd /S /C` shim on Windows: bind the tree to a Job before speaking to it so teardown takes the `node` grandchild too.
    let job = crate::job::join(child.id()).ok();
    let cleanup = |child: &mut Child| {
        if let Some(job) = job.as_ref() {
            job.terminate();
        }
        let _ = child.kill();
        let _ = child.wait();
        if let Some(job) = job.as_ref() {
            let _ = job.wait_empty(Duration::from_secs(2));
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        cleanup(&mut child);
        return Err(format!("{name} has no stdin"));
    };
    let Some(stdout) = child.stdout.take() else {
        drop(stdin);
        cleanup(&mut child);
        return Err(format!("{name} has no stdout"));
    };

    // Drained by its own thread: an undrained pipe fills after ~64 KB and would wedge a chatty process that is otherwise answering fine. The tail is kept rather than the whole stream, the same bound `read_stderr` uses.
    let sink = Arc::new(Mutex::new(Vec::<String>::new()));
    let stderr_done = child.stderr.take().map(|pipe| {
        let (done_tx, done_rx) = mpsc::channel();
        let sink = Arc::clone(&sink);
        thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                let mut kept = sink.lock_or_recover();
                if kept.len() == STDERR_KEEP {
                    kept.remove(0);
                }
                kept.push(line);
            }
            let _ = done_tx.send(());
        });
        done_rx
    });

    if stdin
        .write_all(request.as_bytes())
        .and_then(|()| stdin.flush())
        .is_err()
    {
        drop(stdin);
        cleanup(&mut child);
        return Err(format!("Could not write the request to {name}"));
    }

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let found = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .find_map(|line| answer(&line));
        let _ = tx.send(found);
    });

    let found = rx.recv_timeout(timeout).ok().flatten();
    drop(stdin);
    cleanup(&mut child);
    // The tree is dead, so the pipe is at EOF and this only waits for the reader to notice. Half a second is far past what a local pipe needs and is invisible next to a timeout measured in seconds.
    if let Some(done) = stderr_done {
        let _ = done.recv_timeout(Duration::from_millis(500));
    }
    *stderr = std::mem::take(&mut *sink.lock_or_recover());
    Ok(found)
}

pub(super) fn parse_models_record(line: &str) -> Option<Result<Vec<Value>, ()>> {
    let record = serde_json::from_str::<Value>(line).ok()?;
    if record.get("id").and_then(Value::as_str) != Some("models") {
        return None;
    }
    if record.get("success").and_then(Value::as_bool) != Some(true) {
        return Some(Err(()));
    }
    let models = record
        .pointer("/data/models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Some(Ok(models))
}

/// One-shot model catalog for the follow view. A terminal-owned session has no RPC process to ask, so this starts a throwaway `pi --mode rpc --no-session`, asks for the catalog, and kills it. No session file is touched, so it is safe while the TUI runs.
pub fn pi_models() -> Result<Vec<Value>, String> {
    let found = ask_once(
        Agent::Pi,
        &["--mode", "rpc", "--no-session"],
        "{\"id\":\"models\",\"type\":\"get_available_models\"}\n",
        parse_models_record,
    )?;
    // A refusal and silence read the same to the follow view: no catalog.
    Ok(found.and_then(Result::ok).unwrap_or_default())
}

/// A model as a picker lists it — `ChatModel` in `src/shared/chat.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatModel {
    pub provider: String,
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}
fn extract_context_window(row: &Value) -> Option<u64> {
    let obj = row.as_object()?;
    for key in [
        "contextWindow",
        "context_window",
        "modelContextWindow",
        "model_context_window",
        "maxContextTokens",
        "max_context_tokens",
    ] {
        if let Some(value) = obj.get(key) {
            if let Some(window) = value.as_u64().filter(|w| *w > 0) {
                return Some(window);
            }
            if let Some(window) = value.as_f64().filter(|w| w.is_finite() && *w >= 1.0) {
                return Some(window.round() as u64);
            }
        }
    }
    None
}

/// Convert raw Pi `get_available_models` rows into picker [`ChatModel`] records, preserving `provider`, `id`, display `name`, and `context_window` metadata.
pub fn parse_pi_models(raw: &[Value]) -> Vec<ChatModel> {
    let mut models = Vec::new();
    for value in raw {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if id.is_empty() {
            continue;
        }
        let provider = value
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(id)
            .to_string();
        models.push(ChatModel {
            provider,
            id: id.to_string(),
            name,
            context_window: extract_context_window(value),
        });
    }
    models
}

/// Codex's `model/list` answer as picker rows: `None` for other lines, `Err` on refusal.
/// Hidden or duplicate slugs stay out, matching `codexModelChoices`.
pub(super) fn parse_codex_models_record(line: &str) -> Option<Result<Vec<ChatModel>, String>> {
    let record: Value = serde_json::from_str(line).ok()?;
    if record.get("method").is_some() || record.get("id").and_then(Value::as_u64) != Some(2) {
        return None;
    }
    if let Some(error) = record.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Codex refused to list its models");
        return Some(Err(message.to_string()));
    }
    let rows = record.pointer("/result/data").and_then(Value::as_array);
    let mut models: Vec<ChatModel> = Vec::new();
    for row in rows.into_iter().flatten() {
        let text = |key: &str| {
            row.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let Some(id) = text("model").or_else(|| text("id")) else {
            continue;
        };
        if row.get("hidden").and_then(Value::as_bool) == Some(true)
            || models.iter().any(|model| model.id == id)
        {
            continue;
        }
        models.push(ChatModel {
            provider: "codex".into(),
            id: id.to_string(),
            name: text("displayName").unwrap_or(id).to_string(),
            context_window: extract_context_window(row),
        });
    }
    Some(Ok(models))
}

/// Codex's model catalog, from a throwaway app-server. `model/list` needs no thread, so no rollout is written; ~0.5 s end to end on 0.154.0 (measured).
pub fn list_codex_models() -> Result<Vec<ChatModel>, String> {
    let request = format!(
        "{}\n{CODEX_INITIALIZED}\n{}\n",
        codex_initialize(1),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "model/list",
            "params": { "limit": 100 },
        }),
    );
    ask_once(Agent::Codex, &CODEX_APP_SERVER, &request, parse_codex_models_record)?
        .unwrap_or_else(|| Err("Codex did not list its models in time".into()))
}

