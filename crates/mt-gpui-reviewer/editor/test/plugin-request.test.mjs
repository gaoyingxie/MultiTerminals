// The transport guard in src/plugin-request.js: Orca's host refuses a `plugin.request` whose
// `input` holds `undefined`, NaN or Infinity anywhere ("input: Invalid input" before the worker
// runs), so every payload must reach it as plain JSON.
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { request } from '../src/plugin-request.js'

function capturePlugin() {
  const seen = []
  globalThis.orca = {
    plugin: {
      request: async (name, input) => {
        seen.push({ name, input })
        return { ok: true }
      }
    }
  }
  return seen
}

test('request sends plain JSON: undefined properties are dropped and non-finite numbers become null', async () => {
  const seen = capturePlugin()
  const output = await request('sendReview', {
    target: { kind: 'chat', id: 'x', title: undefined },
    terminalId: undefined,
    count: NaN,
    ratio: Infinity,
    negative: -Infinity,
    nested: { keep: 'yes', gone: undefined, deep: [{ x: undefined, y: 2 }] },
    list: [1, undefined, Infinity],
    flags: [true, false, null]
  })

  assert.deepEqual(output, { ok: true })
  assert.deepEqual(seen, [
    {
      name: 'sendReview',
      input: {
        target: { kind: 'chat', id: 'x' },
        count: null,
        ratio: null,
        negative: null,
        nested: { keep: 'yes', deep: [{ y: 2 }] },
        list: [1, null, null],
        flags: [true, false, null]
      }
    }
  ])
  assert.equal('terminalId' in seen[0].input, false)
  assert.equal('title' in seen[0].input.target, false)
})

test('a missing input becomes an empty object, and a Date becomes its ISO string', async () => {
  const seen = capturePlugin()
  await request('listTargets')
  await request('resolveFile', { at: new Date('2026-12-01T00:00:00.000Z'), nested: { gone: undefined } })

  assert.deepEqual(seen.map((call) => call.input), [
    {},
    { at: '2026-12-01T00:00:00.000Z', nested: {} }
  ])
})

test('the host.call fallback carries the cleaned input too', async () => {
  const calls = []
  globalThis.orca = {
    host: {
      call: async (method, params) => {
        calls.push({ method, params })
        return { output: params.input }
      }
    }
  }

  const output = await request('saveComments', { fileKey: 'k', comments: [{ sentAt: undefined }] })
  assert.deepEqual(output, { fileKey: 'k', comments: [{}] })
  assert.deepEqual(calls[0].params.input, { fileKey: 'k', comments: [{}] })
})

test('a rejected request keeps the host message without the plugin.request wrapper', async () => {
  globalThis.orca = {
    plugin: {
      request: async () => {
        throw new Error('plugin.request failed: input: Invalid input')
      }
    }
  }
  await assert.rejects(request('sendReview', {}), /^Error: input: Invalid input$/)
})
