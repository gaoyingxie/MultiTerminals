//! Lightweight connectivity probes for configured stdio and HTTP MCP servers.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{validate_mcp_server_config, BotMcpServerConfig, BotMcpTransport};

const HTTP_PROBE_TIMEOUT_SECS: u64 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpConnectivityResult {
    pub server_name: String,
    pub transport: BotMcpTransport,
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    pub latency_ms: u64,
}

pub fn test_mcp_server_connectivity(
    server: &BotMcpServerConfig,
    headers: Option<&BTreeMap<String, String>>,
) -> McpConnectivityResult {
    test_mcp_server_connectivity_with(server, headers, default_resolve_stdio_command, default_probe_http_endpoint)
}

pub fn test_mcp_server_connectivity_with<FStdio, FHttp>(
    server: &BotMcpServerConfig,
    headers: Option<&BTreeMap<String, String>>,
    resolve_cmd: FStdio,
    probe_http: FHttp,
) -> McpConnectivityResult
where
    FStdio: FnOnce(&str) -> Option<String>,
    FHttp: FnOnce(&str, Option<&BTreeMap<String, String>>) -> Result<u16, String>,
{
    let started = Instant::now();
    let finish = |ok, message, resolved_command, http_status| McpConnectivityResult {
        server_name: server.name.clone(),
        transport: server.transport,
        ok,
        message,
        resolved_command,
        http_status,
        latency_ms: started.elapsed().as_millis() as u64,
    };
    if let Err(err) = validate_mcp_server_config(server) {
        return finish(false, err, None, None);
    }
    match server.transport {
        BotMcpTransport::Stdio => {
            let cmd = server.command.as_deref().unwrap_or("").trim();
            match resolve_cmd(cmd) {
                Some(resolved) => finish(true, format!("Executable found: {resolved}"), Some(resolved), None),
                None => finish(false, format!("Executable '{cmd}' was not found on PATH or disk"), None, None),
            }
        }
        BotMcpTransport::Http => {
            let url = server.url.as_deref().unwrap_or("");
            match probe_http(url, headers) {
                Ok(status) => {
                    let (ok, message) = if status < 400 || status == 405 {
                        (true, format!("HTTP endpoint reachable (HTTP {status})"))
                    } else if status == 401 || status == 403 {
                        (false, format!("HTTP endpoint rejected credentials (HTTP {status})"))
                    } else {
                        (false, format!("HTTP endpoint returned error status (HTTP {status})"))
                    };
                    finish(ok, message, None, Some(status))
                }
                Err(err) => finish(false, format!("HTTP connectivity check failed: {err}"), None, None),
            }
        }
    }
}

fn default_resolve_stdio_command(cmd: &str) -> Option<String> {
    if cmd.contains(['\\', '/']) {
        let path = Path::new(cmd);
        return path.is_file().then(|| path.to_string_lossy().into_owned());
    }
    mt_host::which::which(cmd)
}

fn default_probe_http_endpoint(url: &str, headers: Option<&BTreeMap<String, String>>) -> Result<u16, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(HTTP_PROBE_TIMEOUT_SECS))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;
    let mut req = client.head(url);
    if let Some(map) = headers {
        for (name, value) in map {
            let header_name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("invalid HTTP header name '{name}'"))?;
            let header_value = reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| format!("invalid HTTP header value for '{name}'"))?;
            req = req.header(header_name, header_value);
        }
    }
    Ok(req.send().map_err(|e| e.to_string())?.status().as_u16())
}
