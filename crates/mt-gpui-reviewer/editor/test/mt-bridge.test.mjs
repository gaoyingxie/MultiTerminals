// Pure-Node unit tests for MultiTerminals' WebView2 bridge (`src/mt-bridge.js`).
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createMtBridge, installMtBridge } from '../src/mt-bridge.js'

function fakeHost({ token = 'tok123', version = 1, docBytes = new Uint8Array([80, 75, 3, 4]) } = {}) {
  const posted = []
  const fetched = []
  const errors = []
  const themeProps = new Map()
  const host = {
    __MT_REVIEWER_BOOT__: { token, version, docBaseUrl: 'http://mtpptx.localhost' },
    __mtReviewerOnDocError: (msg) => errors.push(msg),
    ipc: {
      postMessage: (raw) => posted.push(JSON.parse(raw))
    },
    document: {
      documentElement: {
        style: {
          colorScheme: '',
          setProperty: (k, v) => themeProps.set(k, v)
        }
      }
    },
    fetch: async (url) => {
      fetched.push(url)
      return {
        ok: true,
        status: 200,
        arrayBuffer: async () => docBytes.buffer.slice(docBytes.byteOffset, docBytes.byteOffset + docBytes.byteLength)
      }
    }
  }
  return { host, posted, fetched, errors, themeProps }
}

test('bridge fetches initial document and refetches on version push', async () => {
  const { host, fetched } = fakeHost({ token: 'abc', version: 1 })
  const bridge = createMtBridge(host)
  const seen = []
  bridge.orca.document.onDidChange((doc) => seen.push(doc))
  await new Promise((r) => setTimeout(r, 10))

  assert.equal(fetched.length, 1)
  assert.equal(fetched[0], 'http://mtpptx.localhost/doc?token=abc&v=1')
  assert.equal(seen.length, 1)
  assert.equal(seen[0].version, 1)
  assert.equal(seen[0].content.kind, 'bytes')
  assert.equal(seen[0].content.bytes.byteLength, 4)

  bridge.notifyDocumentChanged(2)
  await new Promise((r) => setTimeout(r, 10))
  assert.equal(fetched.length, 2)
  assert.equal(fetched[1], 'http://mtpptx.localhost/doc?token=abc&v=2')
  assert.equal(seen.length, 2)
  assert.equal(seen[1].version, 2)
})

test('bridge correlates IPC requests and handles errors and timeouts', async () => {
  const { host, posted } = fakeHost({ token: 'sec99' })
  const bridge = createMtBridge(host)

  const okPromise = bridge.orca.plugin.request('listTargets', { scope: 'proj' })
  assert.equal(posted.length, 1)
  assert.equal(posted[0].token, 'sec99')
  assert.equal(posted[0].name, 'listTargets')
  assert.deepEqual(posted[0].input, { scope: 'proj' })

  assert.equal(bridge.resolveRequest(posted[0].id, true, { targets: [1] }), true)
  assert.deepEqual(await okPromise, { targets: [1] })
  assert.equal(bridge.pendingCount(), 0)

  const errPromise = bridge.orca.plugin.request('sendReview', {})
  assert.equal(posted.length, 2)
  bridge.resolveRequest(posted[1].id, false, { message: 'Session closed' })
  await assert.rejects(errPromise, /Session closed/)

  const timeoutPromise = bridge.orca.plugin.request('slowOp', {}, { timeoutMs: 15 })
  await assert.rejects(timeoutPromise, /timed out/)
  assert.equal(bridge.pendingCount(), 0)
})

test('bridge maps allowed --orca-* theme tokens, ignores unknown keys, and preserves existing orca shim', () => {
  const { host, themeProps } = fakeHost()
  host.orca = { existing: true }
  const bridge = installMtBridge(host)
  assert.equal(host.orca.existing, true)

  host.__mtSetTheme(
    {
      '--orca-background': '#111111',
      '--orca-foreground': '#eeeeee',
      '--evil-var': 'red'
    },
    'dark'
  )
  assert.equal(host.document.documentElement.style.colorScheme, 'dark')
  assert.equal(themeProps.get('--orca-background'), '#111111')
  assert.equal(themeProps.get('--orca-foreground'), '#eeeeee')
  assert.equal(themeProps.has('--evil-var'), false)

  let flushed = false
  host.__mtReviewerFlushHandler = () => {
    flushed = true
  }
  host.__mtReviewerFlushSave()
  assert.equal(flushed, true)
  assert.equal(bridge.pendingCount(), 0)
})

test('bridge reports fetch failure via __mtReviewerOnDocError without throwing', async () => {
  const { host, errors } = fakeHost()
  host.fetch = async () => ({ ok: false, status: 404 })
  const bridge = createMtBridge(host)
  bridge.orca.document.onDidChange(() => {})
  await new Promise((r) => setTimeout(r, 10))
  assert.equal(errors.length, 1)
  assert.match(errors[0], /404/)
})

test('bridge serializes token and id as the first envelope fields and rejects immediately on host error', async () => {
  const rawPayloads = []
  const { host } = fakeHost({ token: 'cap-token' })
  host.ipc.postMessage = (raw) => rawPayloads.push(raw)
  const bridge = createMtBridge(host)

  const pending = bridge.orca.plugin.request('saveComments', { fileKey: 'k', comments: [] })
  assert.equal(rawPayloads.length, 1)
  assert.ok(rawPayloads[0].startsWith('{"token":"cap-token","id":"req-1",'), rawPayloads[0].slice(0, 60))

  // Host's ParsedIpc::Rejected / size-limit reply rejects the promise immediately.
  const t0 = Date.now()
  bridge.resolveRequest('req-1', false, { message: 'Reviewer request exceeds the maximum message size of 8 MiB' })
  await assert.rejects(pending, /maximum message size/)
  assert.ok(Date.now() - t0 < 1000)
  assert.equal(bridge.pendingCount(), 0)
})
