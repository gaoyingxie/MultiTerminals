import assert from 'node:assert/strict'
import test from 'node:test'
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import piBot, { MAX_MEMORY_CHARS, MEMORY_TRUNCATION_NOTE } from '../extensions/pi-bot.ts'

type Handler = (event: unknown, ctx?: unknown) => unknown

function installPi() {
  const handlers = new Map<string, Handler>()
  piBot({
    on(name: string, fn: Handler) {
      handlers.set(name, fn)
    },
  })
  const fire = (name: string, event: unknown, ctx?: unknown) => handlers.get(name)?.(event, ctx)
  return { handlers, fire }
}

function ctxFor(sessionId: string) {
  return { sessionManager: { getSessionId: () => sessionId } }
}

test('pi-bot freezes the system prompt snapshot per session to protect prefix cache', () => {
  const home = mkdtempSync(join(tmpdir(), 'mt-pi-bot-cache-'))
  const prev = {
    id: process.env.MT_BOT_ID,
    home: process.env.MT_BOT_HOME,
    cmd: process.env.MT_BOT_CMD,
    role: process.env.MT_BOT_SESSION_ROLE,
  }
  try {
    process.env.MT_BOT_ID = 'bot_cache_test'
    process.env.MT_BOT_HOME = home
    process.env.MT_BOT_CMD = 'node "mt-bot.mjs"'
    process.env.MT_BOT_SESSION_ROLE = 'main'
    writeFileSync(join(home, 'SOUL.md'), 'SOUL v1')
    writeFileSync(join(home, 'MEMORY.md'), 'MEMORY v1')

    const pi = installPi()
    assert.ok(pi.handlers.has('before_agent_start'))
    assert.ok(pi.handlers.has('session_start'))
    const ctx = ctxFor('session-one')
    const first = pi.fire('before_agent_start', { systemPrompt: 'BASE' }, ctx) as {
      systemPrompt: string
    }
    assert.ok(first.systemPrompt.startsWith('BASE\n\n'))
    const suffix1 = first.systemPrompt.slice('BASE\n\n'.length)
    assert.match(suffix1, /MEMORY v1/)
    assert.match(suffix1, /SOUL v1/)

    // Disk changes mid-session must not alter the cached system prompt.
    writeFileSync(join(home, 'MEMORY.md'), 'MEMORY v2 changed')
    mkdirSync(join(home, 'memory'), { recursive: true })
    writeFileSync(join(home, 'memory', '2026-01-01.md'), 'new daily note')
    const second = pi.fire('before_agent_start', { systemPrompt: 'BASE' }, ctx) as {
      systemPrompt: string
    }
    const suffix2 = second.systemPrompt.slice('BASE\n\n'.length)
    assert.equal(suffix2, suffix1, 'same session must byte-identically reuse cached suffix')

    // Switching to a new session (or /clear via session_start) re-snapshots.
    const other = pi.fire('before_agent_start', { systemPrompt: 'BASE' }, ctxFor('session-two')) as {
      systemPrompt: string
    }
    assert.match(other.systemPrompt, /MEMORY v2 changed/)
    assert.match(other.systemPrompt, /memory\/2026-01-01\.md/)
    assert.notEqual(other.systemPrompt.slice('BASE\n\n'.length), suffix1)

    pi.fire('session_start', {}, ctx)
    const afterClear = pi.fire('before_agent_start', { systemPrompt: 'BASE' }, ctx) as {
      systemPrompt: string
    }
    assert.match(afterClear.systemPrompt, /MEMORY v2 changed/)
    assert.match(afterClear.systemPrompt, /memory\/2026-01-01\.md/)
  } finally {
    for (const [key, value] of [
      ['MT_BOT_ID', prev.id],
      ['MT_BOT_HOME', prev.home],
      ['MT_BOT_CMD', prev.cmd],
      ['MT_BOT_SESSION_ROLE', prev.role],
    ] as const) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
    rmSync(home, { recursive: true, force: true })
  }
})

test('pi-bot caps MEMORY.md at 8000 chars on a line boundary with the shared note', () => {
  const home = mkdtempSync(join(tmpdir(), 'mt-pi-bot-memory-cap-'))
  const prev = {
    id: process.env.MT_BOT_ID,
    home: process.env.MT_BOT_HOME,
    cmd: process.env.MT_BOT_CMD,
  }
  try {
    process.env.MT_BOT_ID = 'bot_memory_cap'
    process.env.MT_BOT_HOME = home
    process.env.MT_BOT_CMD = 'node "mt-bot.mjs"'
    delete process.env.MT_BOT_SESSION_ROLE
    const lines = Array.from({ length: 900 }, (_, i) => `fact line ${String(i).padStart(4, '0')}`)
    writeFileSync(join(home, 'MEMORY.md'), lines.join('\n'))

    const pi = installPi()
    const out = pi.fire('before_agent_start', { systemPrompt: 'BASE' }, ctxFor('cap-s')) as {
      systemPrompt: string
    }
    assert.ok(out.systemPrompt.includes(MEMORY_TRUNCATION_NOTE))
    assert.equal(out.systemPrompt.split(MEMORY_TRUNCATION_NOTE).length - 1, 1)
    const marker = '### Long-Term Memory (MEMORY.md)\n'
    const start = out.systemPrompt.indexOf(marker) + marker.length
    const end = out.systemPrompt.indexOf(`\n${MEMORY_TRUNCATION_NOTE}`, start)
    assert.ok(start > marker.length - 1 && end > start)
    const body = out.systemPrompt.slice(start, end)
    assert.ok(body.length <= MAX_MEMORY_CHARS, `memory body must stay <= ${MAX_MEMORY_CHARS} (got ${body.length})`)
    for (const line of body.split('\n')) {
      assert.match(line, /^fact line \d{4}$/, `truncation must land on complete lines: ${JSON.stringify(line)}`)
    }
  } finally {
    for (const [key, value] of [
      ['MT_BOT_ID', prev.id],
      ['MT_BOT_HOME', prev.home],
      ['MT_BOT_CMD', prev.cmd],
    ] as const) {
      if (value === undefined) delete process.env[key]
      else process.env[key] = value
    }
    rmSync(home, { recursive: true, force: true })
  }
})
