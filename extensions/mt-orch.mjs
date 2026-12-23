#!/usr/bin/env node
/**
 * MultiTerminals local orchestration bridge CLI (`mt-orch.mjs`).
 *
 * Deployed by `crates/mt-core/src/orchestration/mod.rs` into the app's user-data
 * directory and exposed to agent sessions via `MT_ORCH_CMD`. Every request
 * talks only to the app's loopback HTTP server (`MT_ORCH_URL`) using the
 * per-launch Bearer secret (`MT_ORCH_TOKEN`).
 *
 * Zero third-party dependencies: relies on Node 22+ built-in `fetch`.
 */

import process from 'node:process'

const USAGE = `Usage: mt-orch <command> [options]

Commands:
  spawn       --task <text|-> [--agent pi|claude|codex] [--cwd <dir>] [--title <name>] [--provider <p>] [--model <id>] [--effort <level>] [--worktree] [--run <id>] [--task-id <id>] [--item <item_id>] [--send-key <key>] [--timeout <secs>] [--permission default|full]
  models [--agent pi|claude|codex]
  send   --to <worker_id> --message <text|->
  ask    --question <text|-> [--option <choice>...] [--options <a,b,c>]
  done   --summary <text|-> [--status completed|failed] [--artifact <path>...] [--artifacts <a,b>]
  list
  stop   (--worker <worker_id> | --all)
  reset-breaker
  resume      --worker <worker_id> [--message <text|->]
  run-create  --title <name>
  runs
  task-create --run <run_id> --title <name> [--description <text|->] [--deps id1,id2] [--gate]
  tasks       [--run <run_id>] [--ready]
  gate-decide --task <task_id> (--approve | --reject) [--note <text>]
  cleanup     [--dry-run] [--force]

Notes:
  - Omit --agent to inherit the current session agent. For pi, --model <provider>/<id> is accepted; claude and codex take the model id alone.
  - Pass "-" for --task / --message / --question / --summary / --description to read multi-line text from stdin.
  - Add --worktree when multiple workers edit the same git repository in parallel.
`

function fail(message, code = 1) {
  process.stderr.write(`${message}\n`)
  process.exit(code)
}

async function readStdin() {
  const chunks = []
  for await (const chunk of process.stdin) {
    chunks.push(typeof chunk === 'string' ? Buffer.from(chunk) : chunk)
  }
  return Buffer.concat(chunks).toString('utf8')
}

function parseFlags(argv) {
  const flags = Object.create(null)
  const multi = Object.create(null)
  const positionals = []
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    if (!arg.startsWith('--') || arg === '--') {
      positionals.push(arg)
      continue
    }
    const eq = arg.indexOf('=')
    let key
    let val
    if (eq !== -1) {
      key = arg.slice(2, eq)
      val = arg.slice(eq + 1)
    } else {
      key = arg.slice(2)
      const next = argv[i + 1]
      if (next !== undefined && (!next.startsWith('--') || next === '-')) {
        val = next
        i++
      } else {
        val = true
      }
    }
    flags[key] = val
    if (typeof val === 'string') {
      if (!multi[key]) multi[key] = []
      multi[key].push(val)
    }
  }
  return { flags, multi, positionals }
}

async function resolveText(value, flagName) {
  if (value === '-') {
    const text = (await readStdin()).trim()
    if (!text) fail(`Empty stdin provided for --${flagName} -`)
    return text
  }
  if (typeof value !== 'string' || !value.trim()) {
    fail(`Missing required --${flagName}`)
  }
  return value.trim()
}

function splitList(single, repeated) {
  const out = []
  if (typeof single === 'string' && single.trim()) {
    for (const part of single.split(',')) {
      const trimmed = part.trim()
      if (trimmed) out.push(trimmed)
    }
  }
  if (Array.isArray(repeated)) {
    for (const item of repeated) {
      const trimmed = item.trim()
      if (trimmed) out.push(trimmed)
    }
  }
  return out
}

async function request(method, path, body) {
  const baseUrl = process.env.MT_ORCH_URL?.trim()
  const token = process.env.MT_ORCH_TOKEN?.trim()
  const sessionId = process.env.MT_SESSION_ID?.trim()
  if (!baseUrl || !token || !sessionId) {
    fail('Orchestration environment is not configured (need MT_ORCH_URL, MT_ORCH_TOKEN, MT_SESSION_ID)')
  }

  const headers = {
    Authorization: `Bearer ${token}`,
    'X-MT-Session-Id': sessionId,
  }
  if (process.env.MT_ORCH_ROLE?.trim()) {
    headers['X-MT-Orch-Role'] = process.env.MT_ORCH_ROLE.trim()
  }
  if (process.env.MT_WORKER_ID?.trim()) {
    headers['X-MT-Worker-Id'] = process.env.MT_WORKER_ID.trim()
  }
  if (process.env.MT_BOT_ID?.trim()) {
    headers['X-MT-Bot-Id'] = process.env.MT_BOT_ID.trim()
  }
  if (body !== undefined) {
    headers['Content-Type'] = 'application/json'
  }

  let res
  try {
    res = await fetch(`${baseUrl.replace(/\/+$/, '')}${path}`, {
      method,
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    })
  } catch (err) {
    fail(`Failed to reach orchestration server at ${baseUrl}: ${err?.message ?? err}`)
  }

  const raw = await res.text()
  let parsed = null
  try {
    parsed = raw ? JSON.parse(raw) : null
  } catch {
    parsed = null
  }

  if (!res.ok) {
    const msg = parsed?.error || raw || `HTTP ${res.status}`
    fail(`Error (${res.status}): ${msg}`)
  }

  process.stdout.write(`${parsed !== null ? JSON.stringify(parsed, null, 2) : raw}\n`)
}

async function main() {
  const [, , cmd, ...rest] = process.argv
  if (!cmd || cmd === 'help' || cmd === '--help' || cmd === '-h') {
    process.stdout.write(USAGE)
    return
  }

  const { flags, multi, positionals } = parseFlags(rest)

  switch (cmd) {
    case 'spawn': {
      const taskInput = flags.task ?? positionals[0]
      const task = await resolveText(taskInput, 'task')
      const payload = { task }
      if (typeof flags.agent === 'string') payload.agent = flags.agent.trim()
      if (typeof flags.cwd === 'string') payload.cwd = flags.cwd.trim()
      if (typeof flags.title === 'string') payload.title = flags.title.trim()
      if (typeof flags.provider === 'string') payload.provider = flags.provider.trim()
      if (typeof flags.model === 'string') payload.model = flags.model.trim()
      if (typeof flags.effort === 'string') payload.effort = flags.effort.trim()
      if (flags.worktree === true) payload.worktree = true
      if (typeof flags.run === 'string') payload.runId = flags.run.trim()
      if (typeof flags['task-id'] === 'string') payload.taskId = flags['task-id'].trim()
      if (typeof flags.item === 'string' && flags.item.trim()) payload.itemId = flags.item.trim()
      if (typeof flags['send-key'] === 'string') payload.sendKey = flags['send-key'].trim()
      if (typeof flags.timeout === 'string') {
        const secs = Number(flags.timeout.trim())
        if (!Number.isInteger(secs) || secs < 0) fail('Invalid --timeout value (expected non-negative integer seconds)')
        payload.timeoutSecs = secs
      }
      if (typeof flags.permission === 'string') payload.permission = flags.permission.trim()
      await request('POST', '/v1/spawn', payload)
      return
    }
    case 'models': {
      const agent = typeof flags.agent === 'string' ? flags.agent.trim() : positionals[0]
      const query = agent ? `?agent=${encodeURIComponent(agent)}` : ''
      await request('GET', `/v1/models${query}`)
      return
    }
    case 'send': {
      const workerId = typeof flags.to === 'string' ? flags.to.trim() : positionals[0]
      if (!workerId) fail('Missing required --to <worker_id>')
      const message = await resolveText(flags.message ?? positionals[1], 'message')
      await request('POST', '/v1/send', { workerId, message })
      return
    }
    case 'ask': {
      const question = await resolveText(flags.question ?? positionals[0], 'question')
      const options = splitList(flags.options, multi.option)
      const payload = { question, options }
      if (process.env.MT_WORKER_ID?.trim()) {
        payload.workerId = process.env.MT_WORKER_ID.trim()
      }
      await request('POST', '/v1/ask', payload)
      return
    }
    case 'done': {
      const summary = await resolveText(flags.summary ?? positionals[0], 'summary')
      const status = typeof flags.status === 'string' ? flags.status.trim() : 'completed'
      const artifacts = splitList(flags.artifacts, multi.artifact)
      const payload = { summary, status, artifacts }
      if (process.env.MT_WORKER_ID?.trim()) {
        payload.workerId = process.env.MT_WORKER_ID.trim()
      }
      await request('POST', '/v1/done', payload)
      return
    }
    case 'list': {
      await request('GET', '/v1/workers')
      return
    }
    case 'stop': {
      const all = flags.all === true
      const workerId = typeof flags.worker === 'string' ? flags.worker.trim() : positionals[0]
      if (!all && !workerId) {
        fail('Specify --worker <worker_id> or --all')
      }
      await request('POST', '/v1/stop', all ? { all: true } : { workerId })
      return
    }
    case 'reset-breaker': {
      await request('POST', '/v1/reset-breaker')
      return
    }
    case 'resume': {
      const workerId = String(flags.worker || '').trim()
      if (!workerId) fail('Missing required flag --worker <worker_id>')
      const payload = { workerId }
      if (typeof flags.message === 'string') {
        payload.message = await resolveText(flags.message, 'message')
      }
      await request('POST', '/v1/resume', payload)
      return
    }
    case 'run-create': {
      const title = String(flags.title || '').trim()
      if (!title) fail('Missing required flag --title <name>')
      await request('POST', '/v1/run/create', { title })
      return
    }
    case 'runs': {
      await request('GET', '/v1/runs')
      return
    }
    case 'task-create': {
      const runId = String(flags.run || '').trim()
      const title = String(flags.title || '').trim()
      if (!runId) fail('Missing required flag --run <run_id>')
      if (!title) fail('Missing required flag --title <name>')
      const payload = { runId, title }
      if (typeof flags.description === 'string') {
        payload.description = await resolveText(flags.description, 'description')
      }
      if (typeof flags.deps === 'string') {
        payload.deps = flags.deps.split(',').map((s) => s.trim()).filter(Boolean)
      }
      if (flags.gate === true) payload.requiresGate = true
      await request('POST', '/v1/task/create', payload)
      return
    }
    case 'tasks': {
      const params = []
      if (typeof flags.run === 'string' && flags.run.trim()) {
        params.push(`runId=${encodeURIComponent(flags.run.trim())}`)
      }
      if (flags.ready === true) params.push('ready=1')
      const qs = params.length > 0 ? `?${params.join('&')}` : ''
      await request('GET', `/v1/tasks${qs}`)
      return
    }
    case 'gate-decide': {
      const taskId = String(flags.task || '').trim()
      if (!taskId) fail('Missing required flag --task <task_id>')
      const approve = flags.approve === true
      const reject = flags.reject === true
      if (approve === reject) fail('Specify exactly one of --approve or --reject')
      const payload = { taskId, approved: approve }
      if (typeof flags.note === 'string') payload.note = flags.note.trim()
      await request('POST', '/v1/gate/decide', payload)
      return
    }
    case 'cleanup': {
      const payload = {}
      if (flags['dry-run'] === true) payload.dryRun = true
      if (flags.force === true || flags['include-dirty'] === true) payload.includeDirty = true
      await request('POST', '/v1/orch/cleanup', payload)
      return
    }
    default:
      fail(`Unknown command "${cmd}".\n\n${USAGE}`)
  }
}

main().catch((err) => {
  fail(`Unexpected error: ${err?.message ?? err}`)
})
