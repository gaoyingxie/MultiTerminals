import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import http from 'node:http'
import path from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

const ROOT = fileURLToPath(new URL('..', import.meta.url))
const MT_BROWSER_SCRIPT = path.join(ROOT, 'extensions', 'mt-browser.mjs')

function runCli(args, env = {}) {
  return new Promise((resolve) => {
    const mergedEnv = { ...process.env }
    delete mergedEnv.MT_ORCH_URL
    delete mergedEnv.MT_ORCH_TOKEN
    delete mergedEnv.MT_SESSION_ID
    delete mergedEnv.MT_BOT_ID
    delete mergedEnv.MT_BOT_SESSION_ID
    Object.assign(mergedEnv, env)
    execFile(
      process.execPath,
      [MT_BROWSER_SCRIPT, ...args],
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

async function withMockBrowserServer(handler, fn) {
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
        MT_ORCH_URL: baseUrl,
        MT_ORCH_TOKEN: 'browser-test-token',
        MT_SESSION_ID: 'sess-chat-1',
      },
    })
  } finally {
    await new Promise((resolve) => server.close(resolve))
  }
}

test('mt-browser --help prints usage and exits 0', async () => {
  const r = await runCli(['--help'])
  assert.equal(r.code, 0)
  assert.match(r.stdout, /Usage: mt-browser <command>/)
  assert.match(r.stdout, /snapshot/)
  assert.match(r.stdout, /screenshot \[--out <path>\]/)
})

test('mt-browser validates missing env, missing args, and invalid numeric flags', async () => {
  const noEnv = await runCli(['status'])
  assert.notEqual(noEnv.code, 0)
  assert.match(noEnv.stderr, /MT_ORCH_URL/)

  const env = { MT_ORCH_URL: 'http://127.0.0.1:9', MT_ORCH_TOKEN: 'tok' }
  const noNav = await runCli(['navigate'], env)
  assert.notEqual(noNav.code, 0)
  assert.match(noNav.stderr, /Missing required <url>/)

  const noClick = await runCli(['click'], env)
  assert.notEqual(noClick.code, 0)
  assert.match(noClick.stderr, /Missing required <selector>/)

  const noTypeText = await runCli(['type', '#email'], env)
  assert.notEqual(noTypeText.code, 0)
  assert.match(noTypeText.stderr, /Missing required <text>/)

  const badLimit = await runCli(['console', '--limit', '0'], env)
  assert.notEqual(badLimit.code, 0)
  assert.match(badLimit.stderr, /Invalid --limit/)

  const unknown = await runCli(['bogus'], env)
  assert.notEqual(unknown.code, 0)
  assert.match(unknown.stderr, /Unknown command/)
})

test('mt-browser roundtrips all commands against mock loopback HTTP server', async () => {
  await withMockBrowserServer(
    (req, body) => {
      if (req.headers.authorization !== 'Bearer browser-test-token') {
        return { status: 401, json: { ok: false, error: 'invalid bearer token' } }
      }
      if (req.url === '/v1/browser/status') {
        return { status: 200, json: { ok: true, open: true, url: 'http://localhost:3000' } }
      }
      if (req.url === '/v1/browser/open' || req.url === '/v1/browser/navigate') {
        return {
          status: 200,
          json: {
            ok: true,
            url: body.url,
            effects: { consoleErrors: [], httpErrors: [], consoleErrorCount: 0, httpErrorCount: 0 },
          },
        }
      }
      if (req.url.startsWith('/v1/browser/snapshot')) {
        return { status: 200, json: { ok: true, snapshot: { elementCount: 1, elements: [{ ref: 'e1' }] } } }
      }
      if (req.url === '/v1/browser/click') {
        return {
          status: 200,
          json: {
            ok: true,
            clicked: { selector: body.selector },
            effects: { consoleErrors: [], httpErrors: [{ status: 500, url: 'http://localhost:3000/api' }], consoleErrorCount: 0, httpErrorCount: 1 },
          },
        }
      }
      if (req.url === '/v1/browser/type') {
        return { status: 200, json: { ok: true, typed: { selector: body.selector, length: body.text.length } } }
      }
      if (req.url === '/v1/browser/eval') {
        return { status: 200, json: { ok: true, value: 42 } }
      }
      if (req.url.startsWith('/v1/browser/console')) {
        return { status: 200, json: { ok: true, open: true, console: [], httpErrors: [] } }
      }
      if (req.url === '/v1/browser/screenshot') {
        return { status: 200, json: { ok: true, path: body.out || '/tmp/default.png', width: 800, height: 600 } }
      }
      return { status: 404, json: { ok: false, error: 'not found' } }
    },
    async ({ env, requests }) => {
      const rStatus = await runCli(['status'], env)
      assert.equal(rStatus.code, 0, rStatus.stderr)
      assert.equal(JSON.parse(rStatus.stdout).open, true)

      const rOpen = await runCli(['open', 'http://localhost:3000'], env)
      assert.equal(rOpen.code, 0, rOpen.stderr)

      const rNav = await runCli(['navigate', 'http://localhost:3000/app', '--wait', '500'], env)
      assert.equal(rNav.code, 0, rNav.stderr)

      const rSnap = await runCli(['snapshot', '--max', '25'], env)
      assert.equal(rSnap.code, 0, rSnap.stderr)
      assert.equal(JSON.parse(rSnap.stdout).snapshot.elementCount, 1)

      const rClick = await runCli(['click', 'e1'], env)
      assert.equal(rClick.code, 0, rClick.stderr)
      assert.equal(JSON.parse(rClick.stdout).effects.httpErrorCount, 1)

      const rType = await runCli(['type', '#email', 'alice@example.com', '--no-clear', '--submit'], env)
      assert.equal(rType.code, 0, rType.stderr)

      const rEval = await runCli(['eval', '21 * 2'], env)
      assert.equal(rEval.code, 0, rEval.stderr)
      assert.equal(JSON.parse(rEval.stdout).value, 42)

      const rConsole = await runCli(['console', '--limit', '10', '--errors'], env)
      assert.equal(rConsole.code, 0, rConsole.stderr)

      const rShot = await runCli(['screenshot', '--out', 'shot.png'], env)
      assert.equal(rShot.code, 0, rShot.stderr)
      assert.equal(JSON.parse(rShot.stdout).path, 'shot.png')

      assert.equal(requests.length, 9)
      assert.equal(requests[0].method, 'GET')
      assert.equal(requests[0].url, '/v1/browser/status')
      assert.equal(requests[0].headers['x-mt-session-id'], 'sess-chat-1')
      assert.deepEqual(requests[2].body, { url: 'http://localhost:3000/app', waitMs: 500 })
      assert.equal(requests[3].url, '/v1/browser/snapshot?maxElements=25')
      assert.deepEqual(requests[5].body, {
        selector: '#email',
        text: 'alice@example.com',
        clear: false,
        submit: true,
      })
      assert.equal(requests[7].url, '/v1/browser/console?limit=10&errorsOnly=1')
      assert.deepEqual(requests[8].body, { out: 'shot.png' })

      // Bad token returns non-zero exit code with HTTP 401 message.
      const denied = await runCli(['status'], { ...env, MT_ORCH_TOKEN: 'wrong' })
      assert.notEqual(denied.code, 0)
      assert.match(denied.stderr, /401/)
    },
  )
})

test('mt-browser appends upgrade hint on legacy 404 unknown route without duplicating it', async () => {
  await withMockBrowserServer(
    (req) => {
      if (req.url === '/v1/browser/status') {
        return { status: 404, json: { ok: false, error: 'unknown route: GET /v1/browser/status' } }
      }
      return {
        status: 404,
        json: {
          ok: false,
          error:
            'unknown route: GET /v1/browser/console (this MultiTerminals build has no browser bridge; update the app to use mt-browser)',
        },
      }
    },
    async ({ env }) => {
      const legacy = await runCli(['status'], env)
      assert.notEqual(legacy.code, 0)
      assert.match(legacy.stderr, /Error \(404\): unknown route: GET \/v1\/browser\/status/)
      assert.match(
        legacy.stderr,
        /\(this MultiTerminals build has no browser bridge; update the app to use mt-browser\)/,
      )

      const alreadyAnnotated = await runCli(['console'], env)
      assert.notEqual(alreadyAnnotated.code, 0)
      const hits = alreadyAnnotated.stderr.match(/has no browser bridge/g) ?? []
      assert.equal(hits.length, 1)
    },
  )
})
