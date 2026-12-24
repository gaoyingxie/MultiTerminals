//! Node mock-agent script and cross-platform shim installation for chaos tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;

static MOCK_BIN: OnceLock<PathBuf> = OnceLock::new();

const MOCK_AGENT_JS: &str = r##"
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const cfg = JSON.parse(fs.readFileSync(path.join(process.cwd(), 'mock-agent.json'), 'utf8'));
const out = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const logLine = (line) => {
  if (cfg.stdinLog) fs.appendFileSync(cfg.stdinLog, line + '\n');
};
if (cfg.pidLog) fs.appendFileSync(cfg.pidLog, String(process.pid) + '\n');
if (cfg.argvLog) fs.writeFileSync(cfg.argvLog, JSON.stringify(process.argv.slice(2)));
if (cfg.envLog) {
  const keys = cfg.envKeys ?? Object.keys(process.env).filter((key) => key.startsWith('MT_'));
  const picked = {};
  for (const key of keys) if (process.env[key] !== undefined) picked[key] = process.env[key];
  fs.writeFileSync(cfg.envLog, JSON.stringify(picked));
}
const marker = (name) => {
  if (name) fs.appendFileSync(name, 'ok\n');
};

const pending = [];
let waiter = null;
readline.createInterface({ input: process.stdin }).on('line', (line) => {
  logLine(line);
  if (waiter) {
    const resolve = waiter;
    waiter = null;
    resolve(line);
  } else {
    pending.push(line);
  }
});
const nextLine = () => pending.length > 0
  ? Promise.resolve(pending.shift())
  : new Promise((resolve) => { waiter = resolve; });
const parse = (line) => { try { return JSON.parse(line); } catch { return {}; } };
async function waitFor(pred) {
  for (;;) {
    const value = parse(await nextLine());
    if (pred(value)) return value;
  }
}
async function writeOut(obj) {
  const ok = process.stdout.write(JSON.stringify(obj) + '\n');
  if (!ok) await new Promise((resolve) => process.stdout.once('drain', resolve));
}

const scenario = cfg.scenario;
if (scenario === 'stream') {
  const total = cfg.total ?? 360;
  const chunk = cfg.chunk ?? 60;
  for (let i = 1; i <= total; i += 1) {
    out({ type: 'message_update', n: i, assistantMessageEvent: { type: 'text_delta', delta: 't' + i } });
    if (i % chunk === 0 && i < total) await sleep(cfg.pauseMs ?? 50);
  }
  await sleep(30);
  process.exit(0);
} else if (scenario === 'claude_approval') {
  await waitFor((v) => v.type === 'user');
  if (cfg.delayMs) await sleep(cfg.delayMs);
  out({ type: 'control_request', request_id: 'req-1', request: { subtype: 'can_use_tool', tool_name: 'Bash', input: { command: 'echo ok' } } });
  marker(cfg.approvalLog);
  for (let i = 0; i < (cfg.filler ?? 0); i += 1) {
    out({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: 'f' + i } });
  }
  await waitFor((v) => v.type === 'control_response' && v.response?.request_id === 'req-1');
  out({ type: 'result', subtype: 'success', is_error: false, result: 'approved' });
  await sleep(30);
  process.exit(0);
} else if (scenario === 'pi_approval') {
  await waitFor((v) => v.type === 'prompt');
  if (cfg.delayMs) await sleep(cfg.delayMs);
  out({ type: 'extension_ui_request', id: 'ui-1', method: cfg.method ?? 'select', title: 'Pick one', options: ['A', 'B'] });
  marker(cfg.approvalLog);
  for (let i = 0; i < (cfg.filler ?? 0); i += 1) {
    out({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', delta: 'f' + i } });
  }
  await waitFor((v) => v.type === 'extension_ui_response' && v.id === 'ui-1');
  out({ type: 'agent_end', willRetry: false, messages: [{ role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text: 'approved' }] }] });
  await sleep(30);
  process.exit(0);
} else if (scenario === 'idempotent') {
  let count = 0;
  for (;;) {
    await nextLine();
    count += 1;
    out({ type: 'mock_ack', count });
  }
} else if (scenario === 'flood') {
  await waitFor((v) => v.type === 'flood');
  const total = cfg.total ?? 700;
  const pad = 'x'.repeat(cfg.pad ?? 4096);
  for (let i = 1; i <= total; i += 1) {
    await writeOut({ type: 'message_update', n: i, pad });
  }
  for (;;) await nextLine();
} else if (scenario === 'soft_drain') {
  await waitFor((v) => v.type === 'prompt');
  marker(cfg.readyLog);
  await sleep(cfg.workMs ?? 350);
  out({ type: 'agent_end', willRetry: false, messages: [{ role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text: 'done' }] }] });
  await sleep(10);
  process.exit(0);
} else if (scenario === 'paced_stream') {
  await waitFor((v) => v.type === 'prompt');
  const total = cfg.total ?? 100;
  const chunk = cfg.chunk ?? 5;
  for (let i = 1; i <= total; i += 1) {
    out({ type: 'message_update', n: i, assistantMessageEvent: { type: 'text_delta', delta: 't' + i } });
    if (i % chunk === 0) await sleep(cfg.pauseMs ?? 40);
  }
  out({ type: 'agent_end', willRetry: false, messages: [{ role: 'assistant', stopReason: 'stop', content: [{ type: 'text', text: 'done' }] }] });
  await sleep(20);
  process.exit(0);
}
"##;

pub fn install_mock_agent() -> PathBuf {
    MOCK_BIN
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("mt-mock-agent-{}", std::process::id()));
            let _ = fs::create_dir_all(&dir);
            let script = dir.join("mock-agent.mjs");
            fs::write(&script, MOCK_AGENT_JS).unwrap();
            for name in ["pi", "claude", "codex"] {
                #[cfg(windows)]
                {
                    let shim = dir.join(format!("{name}.cmd"));
                    let body = format!("@node \"{}\" %*\r\n", script.display());
                    fs::write(shim, body).unwrap();
                }
                #[cfg(not(windows))]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let shim = dir.join(name);
                    let body = format!("#!/bin/sh\nexec node \"{}\" \"$@\"\n", script.display());
                    fs::write(&shim, body).unwrap();
                    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
            let current = std::env::var_os("PATH").unwrap_or_default();
            let paths = std::iter::once(dir.clone()).chain(std::env::split_paths(&current));
            std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
            dir
        })
        .clone()
}

pub fn write_mock_config(work: &Path, config: Value) {
    fs::create_dir_all(work).unwrap();
    fs::write(
        work.join("mock-agent.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
}
