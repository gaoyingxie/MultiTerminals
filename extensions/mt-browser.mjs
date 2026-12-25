#!/usr/bin/env node
/**
 * MultiTerminals local browser CDP bridge CLI (`mt-browser.mjs`).
 *
 * Deployed by `crates/mt-core/src/orchestration/mod.rs` into the app's user-data
 * directory and exposed to agent sessions via `MT_BROWSER_CMD`. Talks only to the
 * app's loopback HTTP server (`MT_ORCH_URL`) using `Authorization: Bearer $MT_ORCH_TOKEN`.
 *
 * Zero third-party dependencies: relies on Node 22+ built-in `fetch`.
 */

import process from 'node:process'

const USAGE = `Usage: mt-browser <command> [options]

Commands:
  status
  open       [url] [--wait <ms>]
  navigate   <url> [--wait <ms>]
  snapshot   [--max <n>]
  click      <selector> [--wait <ms>]
  type       <selector> <text> [--no-clear] [--submit] [--wait <ms>]
  eval       <expression> [--wait <ms>]
  console    [--limit <n>] [--errors]
  screenshot [--out <path>]

Notes:
  - Default security policy permits only localhost / 127.0.0.1 / [::1] http(s) URLs.
  - Mutating commands (open, navigate, click, type, eval) return structured "effects"
    with newly triggered consoleErrors and httpErrors (HTTP >= 400).
  - Selectors accept CSS selectors or snapshot element refs (e.g. e1 or @e1).
  - Pass "-" for text/expression to read multi-line input from stdin.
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
  const positionals = []
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]
    if (arg === '--') {
      positionals.push(...argv.slice(i + 1))
      break
    }
    if (!arg.startsWith('--')) {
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
      const isBooleanFlag = key === 'errors' || key === 'errors-only' || key === 'no-clear' || key === 'submit'
      const next = argv[i + 1]
      if (!isBooleanFlag && next !== undefined && (!next.startsWith('--') || next === '-')) {
        val = next
        i++
      } else {
        val = true
      }
    }
    flags[key] = val
  }
  return { flags, positionals }
}

function parseOptionalInt(raw, flagName, min = 0) {
  if (raw === undefined) return undefined
  if (typeof raw !== 'string' || !raw.trim()) {
    fail(`Missing value for --${flagName}`)
  }
  const n = Number(raw.trim())
  if (!Number.isInteger(n) || n < min) {
    fail(`Invalid --${flagName} value "${raw}" (expected integer >= ${min})`)
  }
  return n
}

async function resolveTextArg(value, label) {
  if (value === '-') {
    const text = await readStdin()
    if (!text) fail(`Empty stdin provided for ${label}`)
    return text
  }
  if (typeof value !== 'string' || !value.length) {
    fail(`Missing required ${label}`)
  }
  return value
}

async function request(method, path, body) {
  const baseUrl = process.env.MT_ORCH_URL?.trim()
  const token = process.env.MT_ORCH_TOKEN?.trim()
  if (!baseUrl || !token) {
    fail('Browser bridge environment is not configured (need MT_ORCH_URL and MT_ORCH_TOKEN)')
  }

  const headers = {
    Authorization: `Bearer ${token}`,
  }
  if (process.env.MT_SESSION_ID?.trim()) {
    headers['X-MT-Session-Id'] = process.env.MT_SESSION_ID.trim()
  }
  if (process.env.MT_BOT_ID?.trim()) {
    headers['X-MT-Bot-Id'] = process.env.MT_BOT_ID.trim()
  }
  if (process.env.MT_BOT_SESSION_ID?.trim()) {
    headers['X-MT-Bot-Session-Id'] = process.env.MT_BOT_SESSION_ID.trim()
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
    fail(`Failed to reach MultiTerminals browser bridge at ${baseUrl}: ${err?.message ?? err}`)
  }

  const raw = await res.text()
  let parsed = null
  try {
    parsed = raw ? JSON.parse(raw) : null
  } catch {
    parsed = null
  }

  if (!res.ok) {
    let msg = parsed?.error || raw || `HTTP ${res.status}`
    if (
      res.status === 404 &&
      path.startsWith('/v1/browser/') &&
      /unknown route/i.test(msg) &&
      !msg.includes('has no browser bridge')
    ) {
      msg = `${msg} (this MultiTerminals build has no browser bridge; update the app to use mt-browser)`
    }
    fail(`Error (${res.status}): ${msg}`)
  }

  // Never report success (exit 0) when the bridge explicitly signals failure or
  // claims `ok: true` while the browser window is still closed.
  if (parsed && parsed.ok === false) {
    process.stderr.write(`${JSON.stringify(parsed)}\n`)
    fail(`Error (ok:false): ${parsed.error || 'browser bridge returned ok: false'}`)
  }
  if (
    (path === '/v1/browser/open' || path === '/v1/browser/navigate') &&
    parsed &&
    parsed.open === false
  ) {
    const errBody = {
      ok: false,
      error: parsed.error || 'Browser window is not open (open/navigate did not start)',
    }
    process.stderr.write(`${JSON.stringify(errBody)}\n`)
    fail(`Error (503): ${errBody.error}`)
  }

  process.stdout.write(`${parsed !== null ? JSON.stringify(parsed, null, 2) : raw}\n`)
}

async function main() {
  const [, , cmd, ...rest] = process.argv
  if (!cmd || cmd === 'help' || cmd === '--help' || cmd === '-h') {
    process.stdout.write(USAGE)
    return
  }

  const { flags, positionals } = parseFlags(rest)
  if (flags.help === true) {
    process.stdout.write(USAGE)
    return
  }

  switch (cmd) {
    case 'status': {
      await request('GET', '/v1/browser/status')
      return
    }
    case 'open': {
      const url = typeof flags.url === 'string' ? flags.url.trim() : positionals[0]?.trim()
      const payload = {}
      if (url) payload.url = url
      const waitMs = parseOptionalInt(flags.wait, 'wait', 0)
      if (waitMs !== undefined) payload.waitMs = waitMs
      await request('POST', '/v1/browser/open', payload)
      return
    }
    case 'navigate': {
      const url = typeof flags.url === 'string' ? flags.url.trim() : positionals[0]?.trim()
      if (!url) fail('Missing required <url> (usage: mt-browser navigate <url>)')
      const payload = { url }
      const waitMs = parseOptionalInt(flags.wait, 'wait', 0)
      if (waitMs !== undefined) payload.waitMs = waitMs
      await request('POST', '/v1/browser/navigate', payload)
      return
    }
    case 'snapshot': {
      const maxElements = parseOptionalInt(flags.max ?? flags['max-elements'], 'max', 1)
      const qs = maxElements !== undefined ? `?maxElements=${maxElements}` : ''
      await request('GET', `/v1/browser/snapshot${qs}`)
      return
    }
    case 'click': {
      const selector = typeof flags.selector === 'string' ? flags.selector.trim() : positionals[0]?.trim()
      if (!selector) fail('Missing required <selector> (usage: mt-browser click <selector>)')
      const payload = { selector }
      const waitMs = parseOptionalInt(flags.wait, 'wait', 0)
      if (waitMs !== undefined) payload.waitMs = waitMs
      await request('POST', '/v1/browser/click', payload)
      return
    }
    case 'type': {
      const selector = typeof flags.selector === 'string' ? flags.selector.trim() : positionals[0]?.trim()
      if (!selector) fail('Missing required <selector> (usage: mt-browser type <selector> <text>)')
      const rawText = typeof flags.text === 'string'
        ? flags.text
        : (typeof flags.selector === 'string' ? positionals[0] : positionals[1])
      const text = await resolveTextArg(rawText, '<text>')
      const payload = {
        selector,
        text,
        clear: flags['no-clear'] !== true,
        submit: flags.submit === true,
      }
      const waitMs = parseOptionalInt(flags.wait, 'wait', 0)
      if (waitMs !== undefined) payload.waitMs = waitMs
      await request('POST', '/v1/browser/type', payload)
      return
    }
    case 'eval': {
      const rawExpr = typeof flags.expr === 'string' ? flags.expr : positionals.join(' ')
      const expression = (await resolveTextArg(rawExpr, '<expression>')).trim()
      if (!expression) fail('Missing required <expression>')
      const payload = { expression }
      const waitMs = parseOptionalInt(flags.wait, 'wait', 0)
      if (waitMs !== undefined) payload.waitMs = waitMs
      await request('POST', '/v1/browser/eval', payload)
      return
    }
    case 'console': {
      const params = []
      const limit = parseOptionalInt(flags.limit, 'limit', 1)
      if (limit !== undefined) params.push(`limit=${limit}`)
      if (flags.errors === true || flags['errors-only'] === true) params.push('errorsOnly=1')
      const qs = params.length > 0 ? `?${params.join('&')}` : ''
      await request('GET', `/v1/browser/console${qs}`)
      return
    }
    case 'screenshot': {
      const out = typeof flags.out === 'string' ? flags.out.trim() : positionals[0]?.trim()
      const payload = {}
      if (out) payload.out = out
      await request('POST', '/v1/browser/screenshot', payload)
      return
    }
    default:
      fail(`Unknown command "${cmd}".\n\n${USAGE}`)
  }
}

main().catch((err) => {
  fail(`Unexpected error: ${err?.message ?? err}`)
})
