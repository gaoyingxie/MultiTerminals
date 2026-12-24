#!/usr/bin/env node
/**
 * MultiTerminals local Bot CLI bridge (`mt-bot.mjs`).
 *
 * Deployed into the app's user-data directory and exposed to bot chat/automation
 * sessions via `MT_BOT_CMD`. Every request talks only to the app's loopback HTTP
 * server (`MT_BOT_URL`) using the per-launch Bearer secret (`MT_BOT_TOKEN`) and
 * bot identity headers (`X-MT-Bot-Id`, optional `X-MT-Bot-Session-Id`, and
 * `X-MT-Session-Id` for loopback bridge compatibility).
 *
 * Zero third-party dependencies: relies on Node 22+ built-in `fetch`.
 */

import process from 'node:process'
import path from 'node:path'

const USAGE = `Usage: mt-bot <command> [subcommand] [options]

Commands:
  profile
  memory read
  memory append      --text <text|->
  memory note        --name <YYYY-MM-DD|slug> --text <text|-> [--overwrite]
  workspace list     (what each linked project is for)
  workspace note     --project <id> --text <text|->   (record a purpose)
  workspace clear    --project <id>                   (drop a purpose)
  threads            [--all]                           (list threads; --all includes archived)
  thread close       --id <thread_id>                  (close a non-Main thread; never closes Main)
  main reset                                           (archive Main & start a fresh Main thread)
  item list          [--status <planned|working|waiting|needs_you|done|canceled>]
  item create        --title <text> [--description <text|->] [--status <s>] [--priority <low|normal|high|urgent>] [--artifact <path>...] [--artifacts <a,b>]
  item update        --id <id> [--status <s>] [--priority <p>] [--note <text|->] [--artifact <path>] [--file <path>...] [--title <text>] [--description <text|->]
  item ask           --prompt <question|-> [--title <text>] [--id <id>] [--option <choice>...] [--options <a,b,c>] [--file <path>...]
  item link          --id <id> (--worker <wid> | --pr <owner/repo#n|url> | --worktree <path>) [--label <text>] [--url <url>]
  item unlink        --id <id> (--worker <wid> | --pr <owner/repo#n|url> | --worktree <path>)
  automation list
  automation create  --title <text> --prompt <text|-> --kind <cron|interval|once> --expr <expr> [--disabled]
  automation toggle  --id <id> --enabled <true|false>
  automation delete  --id <id>
  roster
  handoff            --to <bot-id|name|folder> --title <title> --message <text|-> [--kind <handoff|question|status>] [--priority <low|normal|high|urgent>]
  handoffs           [--direction <inbox|outbox|all>]
  suggest            --title <text> [--rationale <text|->] [--project <path>] [--priority <low|normal|high|urgent>]
  tools list
  tools test         --name <server-name>
  tools propose      --name <server-name> --url <http(s)-url> [--reason <text|->]
  help

Notes:
  - Pass "-" for --text / --description / --note / --prompt / --message to read multi-line text from stdin.
  - Requires MT_BOT_URL, MT_BOT_TOKEN, and MT_BOT_ID in the environment (MT_BOT_SESSION_ID is optional).
`

const VALID_ITEM_STATUSES = new Set([
  'planned',
  'working',
  'waiting',
  'needs_you',
  'done',
  'canceled',
])

const VALID_ITEM_PRIORITIES = new Set(['low', 'normal', 'high', 'urgent'])
const VALID_SCHEDULE_KINDS = new Set(['cron', 'interval', 'once'])
const VALID_HANDOFF_KINDS = new Set(['handoff', 'question', 'status'])
const VALID_HANDOFF_DIRECTIONS = new Set(['inbox', 'outbox', 'all'])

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

function resolveFileFlags(repeated) {
  if (!Array.isArray(repeated) || repeated.length === 0) return []
  return repeated
    .map((raw) => raw.trim())
    .filter(Boolean)
    .map((raw) => path.resolve(raw))
}

function resolveLinkTarget(flags) {
  const candidates = []
  if (typeof flags.worker === 'string' && flags.worker.trim()) {
    candidates.push({ kind: 'worker', ref: flags.worker.trim() })
  }
  if (typeof flags.pr === 'string' && flags.pr.trim()) {
    candidates.push({ kind: 'pull_request', ref: flags.pr.trim() })
  }
  if (typeof flags.worktree === 'string' && flags.worktree.trim()) {
    candidates.push({ kind: 'worktree', ref: path.resolve(flags.worktree.trim()) })
  }
  if (candidates.length === 0) {
    fail('Specify exactly one target: --worker <wid> | --pr <owner/repo#n|url> | --worktree <path>')
  }
  if (candidates.length > 1) {
    fail('Specify only one target flag per link/unlink call (--worker, --pr, or --worktree)')
  }
  return candidates[0]
}

function validateEnum(value, allowed, flagName) {
  const trimmed = value.trim()
  if (!allowed.has(trimmed)) {
    fail(`Invalid --${flagName} "${trimmed}" (expected one of: ${[...allowed].join(', ')})`)
  }
  return trimmed
}

function parseBoolFlag(value, flagName) {
  if (typeof value !== 'string') {
    fail(`Missing or invalid --${flagName} (expected true or false)`)
  }
  const normalized = value.trim().toLowerCase()
  if (normalized === 'true' || normalized === '1' || normalized === 'yes') return true
  if (normalized === 'false' || normalized === '0' || normalized === 'no') return false
  fail(`Invalid --${flagName} "${value}" (expected true or false)`)
}

function isHelpArg(arg) {
  return arg === 'help' || arg === '--help' || arg === '-h'
}

async function request(method, path, body) {
  const baseUrl = process.env.MT_BOT_URL?.trim()
  const token = process.env.MT_BOT_TOKEN?.trim()
  const botId = process.env.MT_BOT_ID?.trim()
  const sessionId = process.env.MT_BOT_SESSION_ID?.trim()
  const orchSessionId = process.env.MT_SESSION_ID?.trim() || sessionId
  if (!baseUrl || !token || !botId) {
    fail('Bot environment is not configured (need MT_BOT_URL, MT_BOT_TOKEN, MT_BOT_ID)')
  }

  const headers = {
    Authorization: `Bearer ${token}`,
    'X-MT-Bot-Id': botId,
  }
  if (orchSessionId) {
    headers['X-MT-Session-Id'] = orchSessionId
  }
  if (sessionId) {
    headers['X-MT-Bot-Session-Id'] = sessionId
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
    fail(`Failed to reach bot server at ${baseUrl}: ${err?.message ?? err}`)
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

async function handleMemory(sub, rest) {
  if (!sub || isHelpArg(sub)) {
    process.stdout.write(USAGE)
    return
  }
  const { flags, positionals } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }

  switch (sub) {
    case 'read': {
      await request('GET', '/v1/bots/memory')
      return
    }
    case 'append': {
      const text = await resolveText(flags.text ?? positionals[0], 'text')
      await request('POST', '/v1/bots/memory/append', { text })
      return
    }
    case 'note': {
      const name = typeof flags.name === 'string' ? flags.name.trim() : ''
      if (!name) fail('Missing required --name <YYYY-MM-DD|slug>')
      const text = await resolveText(flags.text ?? positionals[0], 'text')
      const overwrite = flags.overwrite === true
      await request('POST', '/v1/bots/memory/note', { name, text, overwrite })
      return
    }
    default:
      fail(`Unknown memory subcommand "${sub}".\n\n${USAGE}`)
  }
}

async function handleItem(sub, rest) {
  if (!sub || isHelpArg(sub)) {
    process.stdout.write(USAGE)
    return
  }
  const { flags, multi, positionals } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }

  switch (sub) {
    case 'list': {
      let query = ''
      if (typeof flags.status === 'string' && flags.status.trim()) {
        const status = validateEnum(flags.status, VALID_ITEM_STATUSES, 'status')
        query = `?status=${encodeURIComponent(status)}`
      }
      await request('GET', `/v1/bots/items${query}`)
      return
    }
    case 'create': {
      const title = typeof flags.title === 'string' ? flags.title.trim() : ''
      if (!title) fail('Missing required --title <text>')
      const payload = { title }
      if (typeof flags.description === 'string') {
        payload.description = await resolveText(flags.description, 'description')
      }
      if (typeof flags.status === 'string') {
        payload.status = validateEnum(flags.status, VALID_ITEM_STATUSES, 'status')
      }
      if (typeof flags.priority === 'string') {
        payload.priority = validateEnum(flags.priority, VALID_ITEM_PRIORITIES, 'priority')
      }
      const artifacts = splitList(flags.artifacts, multi.artifact)
      if (artifacts.length > 0) {
        payload.artifacts = artifacts
      }
      const files = resolveFileFlags(multi.file)
      if (files.length > 0) {
        payload.attachments = files
      }
      await request('POST', '/v1/bots/items', payload)
      return
    }
    case 'update': {
      const id = typeof flags.id === 'string' ? flags.id.trim() : (positionals[0] ?? '').trim()
      if (!id) fail('Missing required --id <item_id>')
      const payload = { id }
      if (typeof flags.title === 'string') {
        const title = flags.title.trim()
        if (!title) fail('Flag --title cannot be empty')
        payload.title = title
      }
      if (typeof flags.description === 'string') {
        payload.description = await resolveText(flags.description, 'description')
      }
      if (typeof flags.status === 'string') {
        payload.status = validateEnum(flags.status, VALID_ITEM_STATUSES, 'status')
      }
      if (typeof flags.priority === 'string') {
        payload.priority = validateEnum(flags.priority, VALID_ITEM_PRIORITIES, 'priority')
      }
      if (typeof flags.note === 'string') {
        payload.note = await resolveText(flags.note, 'note')
      }
      if (typeof flags.artifact === 'string' && flags.artifact.trim()) {
        payload.artifact = flags.artifact.trim()
      }
      const files = resolveFileFlags(multi.file)
      if (files.length > 0) {
        payload.attachments = files
      }
      await request('POST', '/v1/bots/items/update', payload)
      return
    }
    case 'ask': {
      const prompt = await resolveText(flags.prompt ?? positionals[0], 'prompt')
      const options = splitList(flags.options, multi.option)
      const payload = {
        prompt,
        options,
      }
      if (typeof flags.title === 'string' && flags.title.trim()) {
        payload.title = flags.title.trim()
      }
      if (typeof flags.id === 'string' && flags.id.trim()) {
        payload.id = flags.id.trim()
      }
      const files = resolveFileFlags(multi.file)
      if (files.length > 0) {
        payload.attachments = files
      }
      await request('POST', '/v1/bots/items/ask', payload)
      return
    }
    case 'link': {
      const id = typeof flags.id === 'string' ? flags.id.trim() : (positionals[0] ?? '').trim()
      if (!id) fail('Missing required --id <item_id>')
      const target = resolveLinkTarget(flags)
      const payload = { id, kind: target.kind, ref: target.ref }
      if (typeof flags.label === 'string' && flags.label.trim()) {
        payload.label = flags.label.trim()
      }
      if (typeof flags.url === 'string' && flags.url.trim()) {
        payload.url = flags.url.trim()
      }
      await request('POST', '/v1/bots/items/link', payload)
      return
    }
    case 'unlink': {
      const id = typeof flags.id === 'string' ? flags.id.trim() : (positionals[0] ?? '').trim()
      if (!id) fail('Missing required --id <item_id>')
      const target = resolveLinkTarget(flags)
      await request('POST', '/v1/bots/items/unlink', {
        id,
        kind: target.kind,
        ref: target.ref,
      })
      return
    }
    default:
      fail(`Unknown item subcommand "${sub}".\n\n${USAGE}`)
  }
}

async function handleAutomation(sub, rest) {
  if (!sub || isHelpArg(sub)) {
    process.stdout.write(USAGE)
    return
  }
  const { flags, positionals } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }

  switch (sub) {
    case 'list': {
      await request('GET', '/v1/bots/automations')
      return
    }
    case 'create': {
      const title = typeof flags.title === 'string' ? flags.title.trim() : ''
      if (!title) fail('Missing required --title <text>')
      const prompt = await resolveText(flags.prompt, 'prompt')
      if (typeof flags.kind !== 'string' || !flags.kind.trim()) {
        fail('Missing required --kind <cron|interval|once>')
      }
      const scheduleKind = validateEnum(flags.kind, VALID_SCHEDULE_KINDS, 'kind')
      const scheduleExpr = typeof flags.expr === 'string' ? flags.expr.trim() : ''
      if (!scheduleExpr) fail('Missing required --expr <schedule_expr>')
      const payload = {
        title,
        prompt,
        scheduleKind,
        scheduleExpr,
        enabled: flags.disabled !== true,
      }
      await request('POST', '/v1/bots/automations', payload)
      return
    }
    case 'toggle': {
      const id = typeof flags.id === 'string' ? flags.id.trim() : (positionals[0] ?? '').trim()
      if (!id) fail('Missing required --id <automation_id>')
      const enabled = parseBoolFlag(flags.enabled, 'enabled')
      await request('POST', '/v1/bots/automations/update', { id, enabled })
      return
    }
    case 'delete': {
      const id = typeof flags.id === 'string' ? flags.id.trim() : (positionals[0] ?? '').trim()
      if (!id) fail('Missing required --id <automation_id>')
      await request('POST', '/v1/bots/automations/delete', { id })
      return
    }
    default:
      fail(`Unknown automation subcommand "${sub}".\n\n${USAGE}`)
  }
}

async function handleRoster(rest) {
  if (isHelpArg(rest[0])) {
    process.stdout.write(USAGE)
    return
  }
  const { flags } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }
  await request('GET', '/v1/bots/roster')
}

async function handleHandoff(rest) {
  if (isHelpArg(rest[0])) {
    process.stdout.write(USAGE)
    return
  }
  const { flags } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }
  const toBot = typeof flags.to === 'string' ? flags.to.trim() : ''
  if (!toBot) fail('Missing required --to <bot-id|name|folder>')
  const title = typeof flags.title === 'string' ? flags.title.trim() : ''
  if (!title) fail('Missing required --title <title>')
  const message = await resolveText(flags.message, 'message')

  let kind = 'handoff'
  if (flags.kind !== undefined) {
    if (typeof flags.kind !== 'string' || !flags.kind.trim()) {
      fail('Invalid --kind (expected one of: handoff, question, status)')
    }
    kind = validateEnum(flags.kind, VALID_HANDOFF_KINDS, 'kind')
  }

  let priority = 'normal'
  if (flags.priority !== undefined) {
    if (typeof flags.priority !== 'string' || !flags.priority.trim()) {
      fail('Invalid --priority (expected one of: low, normal, high, urgent)')
    }
    priority = validateEnum(flags.priority, VALID_ITEM_PRIORITIES, 'priority')
  }

  await request('POST', '/v1/bots/handoff', {
    toBot,
    title,
    message,
    kind,
    priority,
  })
}

async function handleHandoffs(rest) {
  if (isHelpArg(rest[0])) {
    process.stdout.write(USAGE)
    return
  }
  const { flags } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }
  let direction = 'all'
  if (flags.direction !== undefined) {
    if (typeof flags.direction !== 'string' || !flags.direction.trim()) {
      fail('Invalid --direction (expected one of: inbox, outbox, all)')
    }
    direction = validateEnum(flags.direction, VALID_HANDOFF_DIRECTIONS, 'direction')
  }
  await request('GET', `/v1/bots/handoffs?direction=${encodeURIComponent(direction)}`)
}

async function handleSuggest(rest) {
  if (isHelpArg(rest[0])) {
    process.stdout.write(USAGE)
    return
  }
  const { flags } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }
  const title = requireStringFlag(flags, 'title', 'suggest --title <text>')
  const rationale = await resolveTextFlag(flags.rationale, 'rationale')
  const projectPath = typeof flags.project === 'string' && flags.project.trim()
    ? flags.project.trim()
    : typeof flags.projectPath === 'string' && flags.projectPath.trim()
      ? flags.projectPath.trim()
      : undefined
  let priority = 'normal'
  if (flags.priority !== undefined) {
    if (typeof flags.priority !== 'string' || !flags.priority.trim()) {
      fail('Invalid --priority (expected one of: low, normal, high, urgent)')
    }
    priority = validateEnum(flags.priority, VALID_ITEM_PRIORITIES, 'priority')
  }
  const body = { title, priority }
  if (rationale !== undefined) body.rationale = rationale
  if (projectPath !== undefined) body.projectPath = projectPath
  await request('POST', '/v1/bots/suggestions', body)
}

async function handleTools(sub, rest) {
  if (!sub || isHelpArg(sub)) {
    process.stdout.write(USAGE)
    return
  }
  const { flags } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }
  if (sub === 'list') {
    await request('GET', '/v1/bots/tools')
    return
  }
  if (sub === 'test') {
    const name = requireStringFlag(flags, 'name', 'tools test --name <server-name>')
    await request('POST', '/v1/bots/tools/test', { name })
    return
  }
  if (sub === 'propose') {
    const name = requireStringFlag(flags, 'name', 'tools propose --name <server-name>')
    const url = requireStringFlag(flags, 'url', 'tools propose --url <http(s)-url>')
    const reason = await resolveTextFlag(flags.reason, 'reason')
    const body = { name, url }
    if (reason !== undefined) body.reason = reason
    await request('POST', '/v1/bots/tools/propose', body)
    return
  }
  fail(`Unknown tools subcommand "${sub}". Expected: list, test, propose`)
}

async function handleWorkspace(sub, rest) {
  if (!sub || isHelpArg(sub)) {
    process.stdout.write(USAGE)
    return
  }
  const { flags, positionals } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }

  switch (sub) {
    case 'list': {
      await request('GET', '/v1/bots/workspace')
      return
    }
    case 'note': {
      const projectId = typeof flags.project === 'string' ? flags.project.trim() : ''
      if (!projectId) fail('Missing required --project <projectId>')
      const text = await resolveText(flags.text ?? positionals[0], 'text')
      await request('POST', '/v1/bots/workspace', { projectId, text })
      return
    }
    case 'clear': {
      const projectId = typeof flags.project === 'string' ? flags.project.trim() : ''
      if (!projectId) fail('Missing required --project <projectId>')
      await request('POST', '/v1/bots/workspace', { projectId, text: '' })
      return
    }
    default:
      fail(`Unknown workspace subcommand "${sub}". Expected: list, note, clear`)
  }
}

async function handleThread(sub, rest) {
  if (!sub || isHelpArg(sub)) {
    process.stdout.write(USAGE)
    return
  }
  const { flags, positionals } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }

  switch (sub) {
    case 'list': {
      const query = flags.all === true ? '?includeArchived=true' : ''
      await request('GET', `/v1/bots/threads${query}`)
      return
    }
    case 'close': {
      const id = typeof flags.id === 'string' ? flags.id.trim() : (positionals[0] ?? '').trim()
      if (!id) fail('Missing required --id <thread_id>')
      await request('POST', '/v1/bots/threads/close', { id })
      return
    }
    default:
      fail(`Unknown thread subcommand "${sub}". Expected: list, close`)
  }
}

async function main() {
  const [, , cmd, ...rest] = process.argv
  if (!cmd || isHelpArg(cmd)) {
    process.stdout.write(USAGE)
    return
  }

  switch (cmd) {
    case 'profile': {
      const { flags } = parseFlags(rest)
      if (flags.help === true) {
        process.stdout.write(USAGE)
        return
      }
      await request('GET', '/v1/bots/profile')
      return
    }
    case 'memory': {
      const [sub, ...subRest] = rest
      await handleMemory(sub, subRest)
      return
    }
    case 'workspace': {
      const [sub, ...subRest] = rest
      await handleWorkspace(sub, subRest)
      return
    }
    case 'item': {
      const [sub, ...subRest] = rest
      await handleItem(sub, subRest)
      return
    }
    case 'automation': {
      const [sub, ...subRest] = rest
      await handleAutomation(sub, subRest)
      return
    }
    case 'roster': {
      await handleRoster(rest)
      return
    }
    case 'handoff': {
      await handleHandoff(rest)
      return
    }
    case 'handoffs': {
      await handleHandoffs(rest)
      return
    }
    case 'suggest': {
      await handleSuggest(rest)
      return
    }
    case 'tools': {
      const [sub, ...subRest] = rest
      await handleTools(sub, subRest)
      return
    }
    case 'thread': {
      const [sub, ...subRest] = rest
      await handleThread(sub, subRest)
      return
    }
    case 'threads': {
      if (rest[0] === 'close' || rest[0] === 'list') {
        await handleThread(rest[0], rest.slice(1))
        return
      }
      const { flags } = parseFlags(rest)
      if (flags.help === true) {
        process.stdout.write(USAGE)
        return
      }
      const query = flags.all === true ? '?includeArchived=true' : ''
      await request('GET', `/v1/bots/threads${query}`)
      return
    }
    case 'main': {
      const [sub, ...subRest] = rest
      if (!sub || isHelpArg(sub)) {
        process.stdout.write(USAGE)
        return
      }
      const { flags } = parseFlags(subRest)
      if (flags.help === true) {
        process.stdout.write(USAGE)
        return
      }
      if (sub === 'reset') {
        await request('POST', '/v1/bots/main/reset', {})
        return
      }
      fail(`Unknown main subcommand "${sub}". Expected: reset`)
    }
    default:
      fail(`Unknown command "${cmd}".\n\n${USAGE}`)
  }
}

main().catch((err) => {
  fail(`Unexpected error: ${err?.message ?? err}`)
})
