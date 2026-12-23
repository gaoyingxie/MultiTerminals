//! What pi loaded, read from pi's own resource loader.
//!
//! # Why this is a process and not a field
//!
//! The chat surface's startup card says what the terminal's startup page says —
//! `[Context] [Skills] [Prompts] [Extensions]` — and only pi knows that list. Its
//! RPC vocabulary (`--mode rpc`) has no request for it: `get_commands` answers the
//! *slash commands* a session can run, which is a different question. A card built
//! from that catalog reported 38 "extension commands" while the terminal listed 16
//! extension modules, hid the six extensions that register no command, and could not
//! name a single context file (measured 2026-11-19).
//!
//! `DefaultResourceLoader` is the class pi's TUI fills that page from, and the
//! package exports it. `pi-resources.mjs` builds one for the same `cwd`, so both
//! surfaces answer from the same source instead of from a second set of rules that
//! would drift. The probe also reports the MCP servers `mcp.json` enables for that
//! directory; they ride the same JSON value, so no struct here knows their shape.
//!
//! # Cost
//!
//! ~3 s: 1.5 s to import pi, 1.6 s for the loader, which resolves the installed
//! packages. It runs beside the session's own boot, and the answer is cached per
//! directory for the life of the process — a second chat tab in the same folder
//! pays nothing.
//!
//! # Failure policy
//!
//! Every step returns `Err`, and the caller falls back to the command catalog: a
//! card that lists commands is still true, just coarser. A missing `node`, a pi
//! this module cannot find, a profile it cannot write to — none of them may take a
//! tab down or change what pi itself does.

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::lock::LockOrRecover;
use crate::paths;

/// The probe, embedded like the extensions: one artifact, and `npm run tauri dev`
/// runs exactly what the installer ships.
const PROBE_FILE: &str = "pi-resources.mjs";
const PROBE_SOURCE: &str = include_str!("../../../extensions/pi-resources.mjs");

/// The one line of the probe's stdout this module reads. Anything pi prints before
/// it (a warning, a banner) is ignored rather than parsed.
const MARKER: &str = "__PI_RESOURCES__";

fn cache() -> &'static Mutex<HashMap<String, Value>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Value>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The loaded resources of `cwd`, from the first answer this process got.
///
/// The cache is per directory and never invalidated: changing what pi loads means
/// editing settings, which in this app means a terminal the user is expected to
/// restart anyway. A stale row for one session is the smaller wrong.
pub fn resources(cwd: &str) -> Result<Value, String> {
    if let Some(value) = cache().lock_or_recover().get(cwd) {
        return Ok(value.clone());
    }
    let value = probe(cwd)?;
    cache()
        .lock_or_recover()
        .insert(cwd.to_string(), value.clone());
    Ok(value)
}

/// Run an embedded Node probe script (`node <file> <pi> <cwd> <extra_args>…`) and parse the
/// last stdout line carrying `marker` as JSON.
pub(crate) fn run_probe(
    cwd: &str,
    file: &str,
    source: &str,
    extra_arg: Option<&Path>,
    marker: &str,
    missing_label: &str,
    json_label: &str,
) -> Result<Value, String> {
    if !Path::new(cwd).is_dir() {
        return Err(format!("Working directory does not exist: {cwd}"));
    }
    let pi = crate::chat_process::agent_program(crate::chat_process::Agent::Pi)?;
    let probe = write_probe(file, source)?;
    let node = node_program(&pi)?;

    let mut command = Command::new(&node);
    // Never share jiti's on-disk transform cache with a concurrent Pi chat process.
    command.env("JITI_FS_CACHE", "false");
    command
        .arg(&probe)
        .arg(&pi)
        .arg(cwd)
        .args(extra_arg)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    crate::chat_process::apply_path_budget_to_command(&mut command, Some(&node));

    let output = command
        .output()
        .map_err(|error| format!("Failed to start {node}: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(marker))
        .ok_or_else(|| {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = stderr.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("");
            format!("{missing_label}: {detail}")
        })?;
    serde_json::from_str(line.trim()).map_err(|error| format!("{json_label}: {error}"))
}

fn probe(cwd: &str) -> Result<Value, String> {
    run_probe(
        cwd,
        PROBE_FILE,
        PROBE_SOURCE,
        crate::pi_ext::tab_extension().as_deref(),
        MARKER,
        "pi did not report its loaded resources",
        "Resources are not JSON",
    )
}

/// A probe script on disk, current with the embedded copy.
///
/// Shared with `pi_updates`, which has its own script and its own marker: two probes
/// with two timings, and this is the plumbing both need.
pub(crate) fn write_probe(file: &str, source: &str) -> Result<String, String> {
    let path = paths::user_data_dir().join(file);
    if std::fs::read_to_string(&path).ok().as_deref() != Some(source) {
        std::fs::create_dir_all(paths::user_data_dir())
            .and_then(|()| std::fs::write(&path, source))
            .map_err(|error| format!("Could not write {file}: {error}"))?;
    }
    Ok(path.to_string_lossy().into_owned())
}

/// The interpreter pi itself is installed with.
///
/// An npm shim runs `node` from the shim's own folder when it ships one, and from
/// `PATH` otherwise; this mirrors that order so the probe runs under the same node
/// pi would use.
pub(crate) fn node_program(pi: &str) -> Result<String, String> {
    if let Some(dir) = Path::new(pi).parent() {
        let bundled = dir.join(if cfg!(windows) { "node.exe" } else { "node" });
        if crate::which::is_file(&bundled) {
            return Ok(bundled.to_string_lossy().into_owned());
        }
    }
    crate::which::which("node").ok_or_else(|| "node not found: the pi resource probe needs it".to_string())
}

#[cfg(test)]
mod tests {
    use super::MARKER;
    use serde_json::Value;

    // The probe prints a marker so a warning pi happens to write to stdout cannot be
    // mistaken for the answer — the same reason the reader takes the LAST line.
    #[test]
    fn the_answer_is_the_line_behind_the_marker() {
        let stdout = "some warning\n__PI_RESOURCES__{\"skills\":[]}\n";
        let line = stdout.lines().rev().find_map(|line| line.strip_prefix(MARKER));
        assert_eq!(line, Some("{\"skills\":[]}"));
    }

    #[test]
    fn a_line_without_the_marker_is_not_an_answer() {
        assert_eq!("ExperimentalWarning\n".lines().find_map(|l| l.strip_prefix(MARKER)), None);
    }

    // `mcpServers` is a new key of the same answer, not a new answer: the command
    // hands the renderer an opaque `Value`, so nothing here may grow a struct that
    // would drop it (or any later key) on the way out.
    #[test]
    fn mcp_servers_survive_the_marker_line() {
        let stdout = concat!(
            "ExperimentalWarning\n",
            "__PI_RESOURCES__{\"skills\":[\"grilling\"],",
            "\"mcpServers\":[{\"name\":\"vs-debug\",\"transport\":\"stdio\",\"scope\":\"global\"}]}\n"
        );
        let line = stdout.lines().rev().find_map(|line| line.strip_prefix(MARKER)).expect("an answer");
        let value: Value = serde_json::from_str(line.trim()).expect("JSON");
        assert_eq!(value["mcpServers"][0]["name"], "vs-debug");
        assert_eq!(value["mcpServers"][0]["transport"], "stdio");
        assert_eq!(value["mcpServers"][0]["scope"], "global");
    }

    // A pi whose probe does not know about MCP servers must still answer, and the
    // renderer must be able to tell "not reported" from "reported none".
    #[test]
    fn an_answer_without_mcp_servers_is_still_an_answer() {
        let stdout = "__PI_RESOURCES__{\"skills\":[],\"extensions\":[]}\n";
        let line = stdout.lines().rev().find_map(|line| line.strip_prefix(MARKER)).expect("an answer");
        let value: Value = serde_json::from_str(line.trim()).expect("JSON");
        assert_eq!(value.get("mcpServers"), None);
    }
}
