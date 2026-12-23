/**
 * Unit checks for `extensions/pi-chat.ts`, the pi extension that writes the journal
 * the chat view reads.
 *
 * The extension is pure except for the filesystem, and the filesystem half is the
 * one thing the app cannot recover from silently: a malformed line is a gap in the
 * transcript, and a path that escapes `pi-chat/` is a bug with a security shape.
 * So this file pins both — the record shapes `chat-timeline.ts` will consume, and
 * the journal's own identity (`seq`/`ts`), delta merging, snapshot filtering and
 * size bounds.
 *
 * Run: node --experimental-strip-types tests/test-pi-chat.ts
 */

import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  chatDir,
  eventRecords,
  fitRecord,
  isRenderableEntry,
  JournalWriter,
  journalPath,
  MAX_RECORD_BYTES,
  MAX_SNAPSHOT_BYTES,
  mergeDelta,
  newMapperState,
  snapshotEntries,
  tailEntries,
  type PiChatContext,
} from '../extensions/pi-chat.ts'
import { check, passedCount } from './check.ts'

const SESSION_ID = '01a17c10-face-76ed-b4d0-0a0bf6290086'

const ctx: PiChatContext = {
  cwd: 'C:\\Users\\alice\\projects\\Demo',
  model: { provider: 'demo-provider', id: 'demo-model' },
  thinkingLevel: 'high',
  sessionManager: {
    getSessionId: () => SESSION_ID,
    getSessionFile: () => 'C:\\sessions\\demo.jsonl',
    getSessionName: () => 'demo session',
    getEntries: () => []
  }
}

// ------------------------------------------------------------------ journal path
console.log('\n[path] one journal per session, and only a safe id becomes a name')

check('a pi session id is accepted as a file name', () => {
  const path = journalPath('C:\\data\\pi-chat', SESSION_ID)
  assert.equal(path, join('C:\\data\\pi-chat', `${SESSION_ID}.jsonl`))
})

check('a path separator or dot-dot is refused, not sanitised', () => {
  assert.equal(journalPath('C:\\data', '../escape'), null)
  assert.equal(journalPath('C:\\data', 'a/b'), null)
  assert.equal(journalPath('C:\\data', ''), null)
  assert.equal(journalPath('C:\\data', 'a'.repeat(129)), null)
})

check('the journal folder follows the app data override', () => {
  assert.equal(chatDir({ MT_USER_DATA_DIR: 'C:\\mt' }), join('C:\\mt', 'pi-chat'))
  assert.equal(chatDir({ APPDATA: 'C:\\profile' }), join('C:\\profile', 'MultiTerminals', 'pi-chat'))
})

// ------------------------------------------------------------------ snapshot
console.log('\n[snapshot] only entries a transcript can draw')

check('system messages and extension state are dropped', () => {
  assert.equal(isRenderableEntry({ type: 'message', message: { role: 'system' } }), false)
  assert.equal(isRenderableEntry({ type: 'custom', customType: 'x' }), false)
  assert.equal(isRenderableEntry({ type: 'label', label: 'x' }), false)
  assert.equal(isRenderableEntry({ type: 'usage' }), false)
})

check('conversation and session-shape entries survive', () => {
  assert.equal(isRenderableEntry({ type: 'message', message: { role: 'user' } }), true)
  assert.equal(isRenderableEntry({ type: 'message', message: { role: 'toolResult' } }), true)
  assert.equal(isRenderableEntry({ type: 'compaction', summary: 'x' }), true)
  assert.equal(isRenderableEntry({ type: 'model_change', provider: 'p' }), true)
  assert.equal(isRenderableEntry({ type: 'session_info', name: 'n' }), true)
})

check('the snapshot keeps order and drops the rest', () => {
  const kept = snapshotEntries([
    { type: 'message', message: { role: 'system' } },
    { type: 'message', message: { role: 'user' } },
    { type: 'custom', customType: 'web-search-results' },
    { type: 'message', message: { role: 'assistant' } }
  ])
  assert.deepEqual(
    kept.map((entry) => (entry as { message?: { role?: string } }).message?.role ?? 'other'),
    ['user', 'assistant']
  )
})

check('a history past the cap keeps its newest entries', () => {
  const entries = Array.from({ length: 60 }, (_, index) => ({
    type: 'message',
    id: `m${index}`,
    message: { role: 'user', content: 'x'.repeat(1000) }
  }))
  const { entries: tail, omitted } = tailEntries(entries, 20_000)
  assert.ok(tail.length > 0)
  assert.ok(tail.length < entries.length)
  assert.equal(omitted, entries.length - tail.length)
  assert.equal((tail[tail.length - 1] as { id?: string }).id, 'm59')
})

check('a single oversized entry is still shipped, not dropped', () => {
  const { entries, omitted } = tailEntries([{ type: 'message', id: 'only' }], 1)
  assert.equal(entries.length, 1)
  assert.equal(omitted, 0)
})

// ------------------------------------------------------------------ record size
console.log('\n[bounds] one record cannot be the whole session')

check('a small record is returned untouched', () => {
  const record = { type: 'text_delta', delta: 'hi' }
  assert.equal(fitRecord(record), record)
})

check('an oversized record keeps a marker and bounded text', () => {
  const record = { type: 'tool_end', result: 'x'.repeat(MAX_RECORD_BYTES + 100) }
  const fitted = fitRecord(record) as { truncated?: boolean; result?: string }
  assert.equal(fitted.truncated, true)
  assert.ok((fitted.result ?? '').length < MAX_RECORD_BYTES)
  assert.match(fitted.result ?? '', /characters truncated/)
})

check('an unserialisable payload degrades instead of throwing', () => {
  const cyclic: Record<string, unknown> = { type: 'tool_end' }
  cyclic.self = cyclic
  const fitted = fitRecord(cyclic) as { truncated?: boolean; unserialisable?: boolean }
  assert.equal(fitted.truncated, true)
  assert.equal(fitted.unserialisable, true)
})

// ------------------------------------------------------------------ delta merging
console.log('\n[merge] token updates share a line while they are small')

check('two deltas of the same block merge', () => {
  const previous: Record<string, unknown> = {
    type: 'text_delta',
    messageId: 'm',
    blockIndex: 0,
    channel: 'assistant',
    delta: 'Hel'
  }
  assert.equal(
    mergeDelta(previous, {
      type: 'text_delta',
      messageId: 'm',
      blockIndex: 0,
      channel: 'assistant',
      delta: 'lo'
    }),
    true
  )
  assert.equal(previous.delta, 'Hello')
})

check('a different block or channel never merges', () => {
  const previous = { type: 'text_delta', messageId: 'm', blockIndex: 0, channel: 'assistant', delta: 'a' }
  assert.equal(
    mergeDelta(previous, { type: 'text_delta', messageId: 'm', blockIndex: 1, channel: 'assistant', delta: 'b' }),
    false
  )
  assert.equal(
    mergeDelta(previous, { type: 'text_delta', messageId: 'm', blockIndex: 0, channel: 'reasoning', delta: 'b' }),
    false
  )
})

check('a delta that would grow past the field limit starts a new line', () => {
  const previous = {
    type: 'text_delta',
    messageId: 'm',
    blockIndex: 0,
    channel: 'assistant',
    delta: 'x'.repeat(8192)
  }
  assert.equal(
    mergeDelta(previous, {
      type: 'text_delta',
      messageId: 'm',
      blockIndex: 0,
      channel: 'assistant',
      delta: 'y'
    }),
    false
  )
})

// ------------------------------------------------------------------ event mapping
console.log('\n[mapping] pi events become the wire records the renderer knows')

check('an assistant message streams under a stable local id', () => {
  const state = newMapperState()
  const started = eventRecords(
    'message_start',
    { message: { role: 'assistant', timestamp: 1 } },
    state,
    ctx
  )
  assert.equal(started.length, 1)
  assert.equal(started[0].type, 'message_start')
  assert.equal(started[0].messageId, `${SESSION_ID}:1`)

  const delta = eventRecords(
    'message_update',
    { message: { role: 'assistant' }, assistantMessageEvent: { type: 'text_delta', contentIndex: 2, delta: 'hi' } },
    state,
    ctx
  )
  assert.deepEqual(delta, [
    { type: 'text_delta', messageId: `${SESSION_ID}:1`, blockIndex: 2, channel: 'assistant', delta: 'hi' }
  ])

  // The final message carries the same id, so the timeline replaces the streamed
  // blocks with pi's own text instead of appending a second row.
  const ended = eventRecords(
    'message_end',
    { message: { role: 'assistant', content: [{ type: 'text', text: 'hi' }] } },
    state,
    ctx
  )
  assert.equal(ended[0].type, 'message')
  assert.equal(ended[0].messageId, `${SESSION_ID}:1`)
})

check('thinking deltas carry the reasoning channel', () => {
  const state = newMapperState()
  eventRecords('message_start', { message: { role: 'assistant', timestamp: 1 } }, state, ctx)
  const delta = eventRecords(
    'message_update',
    { message: { role: 'assistant' }, assistantMessageEvent: { type: 'thinking_delta', delta: 'hm' } },
    state,
    ctx
  )
  assert.equal(delta[0].channel, 'reasoning')
})

check('a user message is written once, on message_end', () => {
  const state = newMapperState()
  assert.deepEqual(eventRecords('message_start', { message: { role: 'user', content: 'q' } }, state, ctx), [])
  const ended = eventRecords('message_end', { message: { role: 'user', content: 'q' } }, state, ctx)
  assert.equal(ended.length, 1)
  assert.equal(ended[0].type, 'message')
  // The system prompt is pi's, not part of the conversation: it never reaches a row.
  assert.deepEqual(
    eventRecords('message_end', { message: { role: 'system', content: 'prompt' } }, state, ctx),
    []
  )
})

check('tool lifecycle keeps its call id', () => {
  const state = newMapperState()
  const start = eventRecords(
    'tool_execution_start',
    { toolCallId: 'c1', toolName: 'bash', args: { command: 'ls' } },
    state,
    ctx
  )
  assert.deepEqual(start, [
    { type: 'tool_start', toolCallId: 'c1', toolName: 'bash', args: { command: 'ls' } }
  ])
  const end = eventRecords(
    'tool_execution_end',
    { toolCallId: 'c1', isError: true, durationMs: 12, result: { content: [] } },
    state,
    ctx
  )
  assert.deepEqual(end, [
    { type: 'tool_end', toolCallId: 'c1', isError: true, durationMs: 12, result: { content: [] } }
  ])
})

check('input and queue updates are observable without payloads', () => {
  const state = newMapperState()
  assert.deepEqual(eventRecords('input', { text: 'hello', source: 'interactive', images: [1, 2] }, state, ctx), [
    { type: 'input', text: 'hello', source: 'interactive', images: 2, streamingBehavior: undefined }
  ])
  assert.deepEqual(eventRecords('queue_update', { steering: ['a'], followUp: [] }, state, ctx), [
    { type: 'queue', steering: ['a'], followUp: [] }
  ])
})

check('compaction and retry map to the rows the renderer draws', () => {
  const state = newMapperState()
  assert.deepEqual(eventRecords('session_before_compact', { reason: 'threshold' }, state, ctx), [
    { type: 'compaction_start', reason: 'threshold' }
  ])
  assert.deepEqual(
    eventRecords(
      'session_compact',
      { reason: 'manual', compactionEntry: { summary: 'short' } },
      state,
      ctx
    ),
    [{ type: 'compaction_end', reason: 'manual', summary: 'short' }]
  )
  assert.deepEqual(
    eventRecords('auto_retry_start', { attempt: 1, maxAttempts: 3, errorMessage: '529' }, state, ctx),
    [{ type: 'retry', done: false, attempt: 1, maxAttempts: 3, errorMessage: '529' }]
  )
})

check('model and session changes carry their context', () => {
  const state = newMapperState()
  const model = eventRecords('model_select', { model: {} }, state, ctx)
  assert.deepEqual(model, [
    {
      type: 'model',
      provider: 'demo-provider',
      modelId: 'demo-model',
      name: undefined,
      thinkingLevel: 'high'
    }
  ])
  const session = eventRecords('session_info_changed', { name: 'renamed' }, state, ctx)
  assert.equal(session[0].type, 'session')
  assert.equal(session[0].sessionId, SESSION_ID)
  assert.equal(session[0].sessionFile, 'C:\\sessions\\demo.jsonl')
})

// ------------------------------------------------------------------ writer
console.log('\n[writer] identity, ordering and a snapshot that survives')

const dir = mkdtempSync(join(tmpdir(), 'mt-pi-chat-'))
const file = join(dir, 'journal.jsonl')

check('the journal starts with a snapshot and numbers every line', () => {
  const writer = new JournalWriter(file)
  writer.reset({ sessionId: SESSION_ID }, [
    { type: 'message', message: { role: 'system', content: 'huge prompt' } },
    { type: 'message', message: { role: 'user', content: 'hi' } }
  ])
  writer.push({ type: 'text_delta', messageId: 'm', blockIndex: 0, channel: 'assistant', delta: 'Hel' })
  writer.push({ type: 'text_delta', messageId: 'm', blockIndex: 0, channel: 'assistant', delta: 'lo' })
  writer.flush()
  writer.close()

  const lines = readFileSync(file, 'utf8')
    .trim()
    .split('\n')
    .map((line) => JSON.parse(line) as Record<string, unknown>)

  assert.equal(lines.length, 2)
  assert.equal(lines[0].type, 'snapshot')
  assert.equal(lines[0].sessionId, SESSION_ID)
  assert.equal((lines[0].entries as unknown[]).length, 1)
  assert.deepEqual(
    lines.map((line) => line.seq),
    [1, 2]
  )
  assert.equal(lines[1].type, 'text_delta')
  assert.equal(lines[1].delta, 'Hello')
})

check('a recycled process cannot append to the previous journal', () => {
  const writer = new JournalWriter(file)
  writer.reset({ sessionId: SESSION_ID }, [])
  writer.push({ type: 'agent_start' })
  writer.close()

  const lines = readFileSync(file, 'utf8')
    .trim()
    .split('\n')
    .map((line) => JSON.parse(line) as Record<string, unknown>)
  assert.deepEqual(
    lines.map((line) => line.type),
    ['snapshot', 'agent_start']
  )
})

check('a session past the cap still ships its recent turns', () => {
  // 12 MiB of history against an 8 MiB snapshot: the journal used to carry a bare
  // marker, which left the chat with nothing to draw.
  const big = Array.from({ length: 40 }, (_, index) => ({
    type: 'message',
    id: `m${index}`,
    message: {
      role: 'assistant',
      content: [{ type: 'text', text: `${index}:${'x'.repeat(300 * 1024)}` }]
    }
  }))
  const writer = new JournalWriter(file)
  writer.reset({ sessionId: SESSION_ID }, big)
  writer.close()

  const text = readFileSync(file, 'utf8').trim()
  const header = JSON.parse(text) as {
    type: string
    truncated?: boolean
    omitted?: number
    entries?: { id?: string; message?: { content?: { text?: string }[] } }[]
  }
  assert.equal(header.type, 'snapshot')
  assert.equal(header.truncated, true)
  assert.ok((header.omitted ?? 0) > 0)
  assert.ok(text.length <= MAX_SNAPSHOT_BYTES)
  const entries = header.entries ?? []
  assert.ok(entries.length > 0)
  assert.equal(entries[entries.length - 1].id, 'm39')
  // Kept whole: the cap chose *which* entries, it did not shrink the newest one.
  assert.ok((entries[entries.length - 1].message?.content?.[0]?.text ?? '').length > 300 * 1024)
})

check('an empty history is a real snapshot, not a marker', () => {
  const writer = new JournalWriter(file)
  writer.reset({ sessionId: SESSION_ID }, [])
  writer.close()
  const header = JSON.parse(readFileSync(file, 'utf8').trim()) as Record<string, unknown>
  assert.deepEqual(header.entries, [])
  assert.equal(header.truncated, undefined)
  assert.equal(header.omitted, undefined)
})

check('a failed turn keeps its stop reason for the status row', () => {
  const records = eventRecords(
    'turn_end',
    { message: { role: 'assistant', stopReason: 'error' } },
    newMapperState(),
    ctx
  )
  assert.equal(records[0]?.type, 'turn_end')
  assert.equal(records[0]?.stopReason, 'error')
})

rmSync(dir, { recursive: true, force: true })

console.log(`\n${passedCount()} checks passed`)
