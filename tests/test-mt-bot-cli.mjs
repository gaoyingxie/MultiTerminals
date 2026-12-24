import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import http from 'node:http'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
const MT_BOT_SCRIPT = path.join(ROOT, 'extensions', 'mt-bot.mjs')

function runCli(args, env = {}) {
  const mergedEnv = { ...process.env }
  delete mergedEnv.MT_SESSION_ID
  delete mergedEnv.MT_BOT_SESSION_ID
  Object.assign(mergedEnv, env)
  return new Promise((resolve) => {
    execFile(
      process.execPath,
      [MT_BOT_SCRIPT, ...args],
      { env: mergedEnv },
      (error, stdout, stderr) => {
        resolve({
          code: error ? (typeof error.code === 'number' ? error.code : 1) : 0,
          stdout: String(stdout ?? ''),
          stderr: String(stderr ?? ''),
        })
      },
    )
  })
}

async function withMockBotServer(handler, fn) {
  const requests = []
  const server = http.createServer((req, res) => {
    const chunks = []
    req.on('data', (chunk) => chunks.push(chunk))
    req.on('end', () => {
      const rawBody = Buffer.concat(chunks).toString('utf8')
      const body = rawBody ? JSON.parse(rawBody) : null
      requests.push({
        method: req.method,
        url: req.url,
        headers: req.headers,
        body,
      })
      const reply = handler(req, body)
      res.writeHead(reply.status, { 'Content-Type': 'application/json' })
      res.end(JSON.stringify(reply.json))
    })
  })
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
  const address = server.address()
  const baseUrl = `http://127.0.0.1:${address.port}`
  try {
    return await fn({
      baseUrl,
      requests,
      env: {
        MT_BOT_URL: baseUrl,
        MT_BOT_TOKEN: 'test-token',
        MT_BOT_ID: 'bot_alpha',
      },
    })
  } finally {
    await new Promise((resolve) => server.close(resolve))
  }
}

test('mt-bot thread close and threads close send POST /v1/bots/threads/close', async () => {
  await withMockBotServer(
    (_req, body) => ({
      status: 200,
      json: { ok: true, action: 'deleted', threadId: body.id },
    }),
    async ({ env, requests }) => {
      const r1 = await runCli(['thread', 'close', '--id', 'bsess_side_1'], env)
      assert.equal(r1.code, 0, r1.stderr)
      assert.equal(JSON.parse(r1.stdout).threadId, 'bsess_side_1')

      const r2 = await runCli(['threads', 'close', '--id', 'orch-wrk-done'], env)
      assert.equal(r2.code, 0, r2.stderr)
      assert.equal(JSON.parse(r2.stdout).threadId, 'orch-wrk-done')

      assert.equal(requests.length, 2)
      assert.equal(requests[0].method, 'POST')
      assert.equal(requests[0].url, '/v1/bots/threads/close')
      assert.deepEqual(requests[0].body, { id: 'bsess_side_1' })
      assert.equal(requests[0].headers['x-mt-bot-id'], 'bot_alpha')
      assert.equal(requests[1].url, '/v1/bots/threads/close')
      assert.deepEqual(requests[1].body, { id: 'orch-wrk-done' })
    },
  )
})

test('mt-bot thread close surfaces Main protection rejection and missing --id error', async () => {
  await withMockBotServer(
    () => ({
      status: 403,
      json: {
        ok: false,
        error: 'Main thread cannot be closed; use Reset Main to start a fresh Main context',
      },
    }),
    async ({ env }) => {
      const denied = await runCli(['thread', 'close', '--id', 'bsess_main'], env)
      assert.notEqual(denied.code, 0)
      assert.match(denied.stderr, /403/)
      assert.match(denied.stderr, /Main thread cannot be closed/)

      const missing = await runCli(['thread', 'close'], env)
      assert.notEqual(missing.code, 0)
      assert.match(missing.stderr, /Missing required --id/)
    },
  )
})

test('mt-bot sends loopback session headers and bot session fallback', async () => {
  await withMockBotServer(
    () => ({ status: 200, json: { ok: true, items: [] } }),
    async ({ env, requests }) => {
      const both = await runCli(
        ['item', 'list'],
        { ...env, MT_SESSION_ID: 'orch-sess-1', MT_BOT_SESSION_ID: 'bot-sess-1' },
      )
      assert.equal(both.code, 0, both.stderr)
      assert.equal(requests[0].method, 'GET')
      assert.equal(requests[0].url, '/v1/bots/items')
      assert.equal(requests[0].headers['x-mt-session-id'], 'orch-sess-1')
      assert.equal(requests[0].headers['x-mt-bot-session-id'], 'bot-sess-1')

      const botOnly = await runCli(['item', 'list'], { ...env, MT_BOT_SESSION_ID: 'bot-sess-1' })
      assert.equal(botOnly.code, 0, botOnly.stderr)
      assert.equal(requests[1].headers['x-mt-session-id'], 'bot-sess-1')
      assert.equal(requests[1].headers['x-mt-bot-session-id'], 'bot-sess-1')

      const orchOnly = await runCli(['item', 'list'], { ...env, MT_SESSION_ID: 'orch-sess-1' })
      assert.equal(orchOnly.code, 0, orchOnly.stderr)
      assert.equal(requests[2].headers['x-mt-session-id'], 'orch-sess-1')
      assert.equal(requests[2].headers['x-mt-bot-session-id'], undefined)
    },
  )
})
