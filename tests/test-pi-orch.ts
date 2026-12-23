import assert from 'node:assert/strict'
import test from 'node:test'
import piOrch, { buildGuidance } from '../extensions/pi-orch.ts'

test('buildGuidance returns coordinator and worker prompts and ignores unknown roles', () => {
  const coord = buildGuidance('coordinator', 'node "C:\\data\\mt-orch.mjs"')
  assert.ok(coord)
  assert.match(coord, /spawn --task/)
  assert.match(coord, /--worktree/)
  assert.match(coord, /--help/)
  assert.match(coord, /send --to/)
  assert.match(coord, /Max 8 active workers/)
  assert.match(coord, /Omit `--agent`/)
  assert.match(coord, /Prefer this bridge over built-in subagent\/Agent tools/)
  assert.ok(coord.length <= 850, `coordinator guidance should stay compact (got ${coord.length} chars)`)

  const worker = buildGuidance('worker', 'node "C:\\data\\mt-orch.mjs"')
  assert.ok(worker)
  assert.match(worker, /nested spawn disabled/)
  assert.match(worker, /done --summary/)
  assert.match(worker, /ask --question/)
  assert.ok(worker.length <= 450, `worker guidance should stay compact (got ${worker.length} chars)`)

  assert.equal(buildGuidance('unknown', 'node mt-orch.mjs'), null)
  assert.equal(buildGuidance('coordinator', '   '), null)
})

test('pi-orch registers before_agent_start when MT_ORCH_ROLE and MT_ORCH_CMD are set', () => {
  const prevRole = process.env.MT_ORCH_ROLE
  const prevCmd = process.env.MT_ORCH_CMD
  try {
    process.env.MT_ORCH_ROLE = 'worker'
    process.env.MT_ORCH_CMD = 'node "mt-orch.mjs"'

    const handlers = new Map<string, (event: unknown) => unknown>()
    piOrch({
      on(name: string, fn: (event: unknown) => unknown) {
        handlers.set(name, fn)
      },
    })

    const handler = handlers.get('before_agent_start')
    assert.ok(handler, 'expected before_agent_start handler to be registered')

    const res = handler({ systemPrompt: 'BASE PROMPT' }) as { systemPrompt: string }
    assert.ok(res.systemPrompt.startsWith('BASE PROMPT\n\n'))
    assert.match(res.systemPrompt, /MultiTerminals Worker/)

    // Missing base prompt degrades cleanly to undefined instead of corrupting it.
    assert.equal(handler({}), undefined)
  } finally {
    if (prevRole === undefined) delete process.env.MT_ORCH_ROLE
    else process.env.MT_ORCH_ROLE = prevRole
    if (prevCmd === undefined) delete process.env.MT_ORCH_CMD
    else process.env.MT_ORCH_CMD = prevCmd
  }
})

test('pi-orch is a no-op when orchestration env vars are absent', () => {
  const prevRole = process.env.MT_ORCH_ROLE
  const prevCmd = process.env.MT_ORCH_CMD
  try {
    delete process.env.MT_ORCH_ROLE
    delete process.env.MT_ORCH_CMD

    let registered = false
    piOrch({
      on() {
        registered = true
      },
    })
    assert.equal(registered, false)
  } finally {
    if (prevRole === undefined) delete process.env.MT_ORCH_ROLE
    else process.env.MT_ORCH_ROLE = prevRole
    if (prevCmd === undefined) delete process.env.MT_ORCH_CMD
    else process.env.MT_ORCH_CMD = prevCmd
  }
})
