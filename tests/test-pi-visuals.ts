import assert from 'node:assert/strict'
import test from 'node:test'
import piVisuals, { buildAskingGuidance, buildVisualsGuidance } from '../extensions/pi-visuals.ts'

test('buildVisualsGuidance returns compact inline visual prompt and ignores blank dirs', () => {
  const dir = 'C:\\Users\\alice\\AppData\\Roaming\\MultiTerminals\\chat-visuals\\sess-1234'
  const guidance = buildVisualsGuidance(dir)
  assert.ok(guidance)
  assert.match(guidance, /^## Inline HTML Visuals\n/)
  assert.ok(guidance.includes(dir), 'guidance should embed the actual visuals directory')
  assert.match(guidance, /MT_CHAT_VISUALS_DIR/)
  assert.match(guidance, /\$env:MT_CHAT_VISUALS_DIR/)
  assert.match(guidance, /512 KB/)
  assert.match(guidance, /cdn\.jsdelivr\.net/)
  assert.match(guidance, /unpkg\.com/)
  assert.match(guidance, /cdnjs\.cloudflare\.com/)
  assert.match(guidance, /esm\.sh/)
  assert.match(guidance, /fonts\.googleapis\.com/)
  assert.match(guidance, /fonts\.gstatic\.com/)
  assert.match(guidance, /100vh/)
  assert.match(guidance, /--background/)
  assert.match(guidance, /--chart-1/)
  assert.match(guidance, /--chart-5/)
  assert.match(guidance, /:root/)
  assert.match(guidance, /::visual\{file="latency-by-region-7c1e\.html" title="Latency by region"\}/)
  assert.ok(
    guidance.length <= 1250,
    `visuals guidance should stay compact (got ${guidance.length} chars)`,
  )

  assert.equal(buildVisualsGuidance(''), null)
  assert.equal(buildVisualsGuidance('   \t\n  '), null)
})

test('buildAskingGuidance tells a plain chat to use the card tool', () => {
  const guidance = buildAskingGuidance({})
  assert.ok(guidance)
  assert.match(guidance, /^## Asking the Owner\n/)
  assert.match(guidance, /`ask_user_question`/)
  assert.match(guidance, /clickable option cards/)
  assert.match(guidance, /recommend/)
  assert.match(guidance, /single call/)
  // The habit this exists to break: choices typed out as prose.
  assert.match(guidance, /Never write option lists as chat text/)
  assert.ok(
    guidance.length <= 800,
    `asking guidance should stay compact (got ${guidance.length} chars)`,
  )

  // A Bot chat reads the same rule, plus the approval half, from its preamble.
  assert.equal(buildAskingGuidance({ MT_BOT_ID: 'bot_mx2nsuzi_pu0_0' }), null)
  assert.notEqual(buildAskingGuidance({ MT_BOT_ID: '   ' }), null)
})

test('pi-visuals registers before_agent_start when MT_CHAT_VISUALS_DIR is set', () => {
  const prevDir = process.env.MT_CHAT_VISUALS_DIR
  // A developer's own shell may be a Bot session (`MT_BOT_ID`); this test is the
  // plain-chat case, so the gate has to be cleared explicitly.
  const prevBotId = process.env.MT_BOT_ID
  try {
    process.env.MT_CHAT_VISUALS_DIR = 'C:\\data\\chat-visuals\\tab-1'
    delete process.env.MT_BOT_ID

    const handlers = new Map<string, (event: unknown) => unknown>()
    piVisuals({
      on(name: string, fn: (event: unknown) => unknown) {
        handlers.set(name, fn)
      },
    })

    const handler = handlers.get('before_agent_start')
    assert.ok(handler, 'expected before_agent_start handler to be registered')

    const res = handler({ systemPrompt: 'BASE PROMPT' }) as { systemPrompt: string }
    assert.ok(res.systemPrompt.startsWith('BASE PROMPT\n\n'))
    assert.match(res.systemPrompt, /## Inline HTML Visuals/)
    assert.ok(res.systemPrompt.includes('C:\\data\\chat-visuals\\tab-1'))
    // One hook, one prompt: a project chat also learns to ask in cards.
    assert.match(res.systemPrompt, /## Asking the Owner/)
    assert.match(res.systemPrompt, /`ask_user_question`/)

    // Missing or non-string base prompt degrades cleanly to undefined instead of corrupting it.
    assert.equal(handler({}), undefined)
    assert.equal(handler({ systemPrompt: '' }), undefined)
    assert.equal(handler({ systemPrompt: 123 }), undefined)
    assert.equal(handler(null), undefined)
  } finally {
    if (prevDir === undefined) delete process.env.MT_CHAT_VISUALS_DIR
    else process.env.MT_CHAT_VISUALS_DIR = prevDir
    if (prevBotId === undefined) delete process.env.MT_BOT_ID
    else process.env.MT_BOT_ID = prevBotId
  }
})

test('pi-visuals is a no-op when MT_CHAT_VISUALS_DIR is absent or blank', () => {
  const prevDir = process.env.MT_CHAT_VISUALS_DIR
  try {
    delete process.env.MT_CHAT_VISUALS_DIR

    let registered = false
    piVisuals({
      on() {
        registered = true
      },
    })
    assert.equal(registered, false)

    process.env.MT_CHAT_VISUALS_DIR = '   '
    piVisuals({
      on() {
        registered = true
      },
    })
    assert.equal(registered, false)

    // Missing pi.on also degrades without throwing.
    process.env.MT_CHAT_VISUALS_DIR = 'C:\\data\\chat-visuals\\tab-1'
    assert.doesNotThrow(() => piVisuals(null))
    assert.doesNotThrow(() => piVisuals({}))
  } finally {
    if (prevDir === undefined) delete process.env.MT_CHAT_VISUALS_DIR
    else process.env.MT_CHAT_VISUALS_DIR = prevDir
  }
})

test('a Bot chat gets the visuals section but not the asking one', () => {
  const prevDir = process.env.MT_CHAT_VISUALS_DIR
  const prevBotId = process.env.MT_BOT_ID
  try {
    process.env.MT_CHAT_VISUALS_DIR = 'C:\\data\\chat-visuals\\bot-1'
    process.env.MT_BOT_ID = 'bot_mx2nsuzi_pu0_0'

    const handlers = new Map<string, (event: unknown) => unknown>()
    piVisuals({
      on(name: string, fn: (event: unknown) => unknown) {
        handlers.set(name, fn)
      },
    })
    const handler = handlers.get('before_agent_start')
    assert.ok(handler)

    const res = handler({ systemPrompt: 'BASE PROMPT' }) as { systemPrompt: string }
    assert.match(res.systemPrompt, /## Inline HTML Visuals/)
    // The bot preamble already carries `## Asking the Owner` and the approval half.
    assert.doesNotMatch(res.systemPrompt, /## Asking the Owner/)
  } finally {
    if (prevDir === undefined) delete process.env.MT_CHAT_VISUALS_DIR
    else process.env.MT_CHAT_VISUALS_DIR = prevDir
    if (prevBotId === undefined) delete process.env.MT_BOT_ID
    else process.env.MT_BOT_ID = prevBotId
  }
})
