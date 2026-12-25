import assert from 'node:assert/strict'
import piBrowser, { buildBrowserGuidance } from '../extensions/pi-browser.ts'

{
  const guidance = buildBrowserGuidance('node "C:\\data\\mt-browser.mjs"')
  assert.ok(guidance)
  assert.match(guidance, /MultiTerminals Local Browser/)
  assert.match(guidance, /localhost \/ 127\.0\.0\.1 \/ \[::1\]/)
  assert.match(guidance, /consoleErrors/)
  assert.match(guidance, /httpErrors/)
}

{
  assert.equal(buildBrowserGuidance(''), null)
  assert.equal(buildBrowserGuidance('   '), null)
  assert.equal(buildBrowserGuidance('node "C:\\data\\mt-browser.mjs"', true), null)
}

{
  const prevCmd = process.env.MT_BROWSER_CMD
  const prevOpen = process.env.MT_BROWSER_OPEN
  const prevBot = process.env.MT_BOT_ID
  try {
    process.env.MT_BROWSER_CMD = 'node "mt-browser.mjs"'
    delete process.env.MT_BOT_ID
    delete process.env.MT_BROWSER_OPEN

    // Closed browser: extension registers no prompt and costs zero prompt tax.
    let closedRegistered = false
    piBrowser({
      on() {
        closedRegistered = true
      },
    })
    assert.equal(closedRegistered, false)

    process.env.MT_BROWSER_OPEN = '1'
    let registered: ((event: { systemPrompt: string }, ctx?: unknown) => { systemPrompt: string } | undefined) | null = null
    piBrowser({
      on(event: string, fn: (e: { systemPrompt: string }) => { systemPrompt: string } | undefined) {
        if (event === 'before_agent_start') registered = fn
      },
    })
    assert.ok(registered)
    const out = (registered as (e: { systemPrompt: string }) => { systemPrompt: string } | undefined)({
      systemPrompt: 'base prompt',
    })
    assert.ok(out)
    assert.match(out.systemPrompt, /^base prompt\n\n## MultiTerminals Local Browser/)
  } finally {
    if (prevCmd === undefined) delete process.env.MT_BROWSER_CMD
    else process.env.MT_BROWSER_CMD = prevCmd
    if (prevOpen === undefined) delete process.env.MT_BROWSER_OPEN
    else process.env.MT_BROWSER_OPEN = prevOpen
    if (prevBot === undefined) delete process.env.MT_BOT_ID
    else process.env.MT_BOT_ID = prevBot
  }
}

console.log('test-pi-browser: OK')
