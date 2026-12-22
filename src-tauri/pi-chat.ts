/**
 * The pi extension MultiTerminals loads into every pi tab for the chat view.
 *
 * # Why an extension and not the session file
 *
 * A pi session file is written when a message ENDS (`docs/message-types.md`: a
 * `pending` assistant message is not persisted). Tailing that file would show the
 * chat only after the model had finished streaming — exactly the part of a chat a
 * user wants to watch. The extension runs inside the pi process and receives
 * `message_update`, `tool_execution_*` and `turn_*` as they happen, so it can write
 * a journal the app reads while the answer is still arriving.
 *
 * This is the same injection path as `pi-title.ts`: the app materialises the file
 * into its own data directory and passes `-e <path>` on the command line of the pi
 * tabs it starts. Nothing here touches the user's pi configuration.
 *
 * # What is written
 *
 * One JSONL file per session, `<user data>/pi-chat/<sessionId>.jsonl`. The first
 * line is a `snapshot` with the entries the session already had; every later line is
 * one event. The app reads the file incrementally (see `commands::chat_read`), so
 * record shape is a wire format and this file is its only producer in phase 1.
 *
 * # Failure policy
 *
 * Every filesystem call is swallowed. A read-only profile, a full disk, a path
 * policy — none of them may take pi down or change what pi does. The cost of a lost
 * journal is that the chat view has nothing to show for that tab, which is exactly
 * where it started before this file existed.
 *
 * # What is deliberately not here
 *
 * No parsing of the terminal, no session-file tailing, no RPC. Phase 1 is read-only
 * in the sense that the app never writes to this journal; the user still types into
 * the terminal, and the extension only observes. Phase 2 replaces the producer with
 * `pi --mode rpc` while keeping the same record shapes the app renders.
 */

import { appendFileSync, mkdirSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'

/** The part of `process.env` this file reads. Declared to stay off Node's types. */
export interface PiChatEnv {
  MT_USER_DATA_DIR?: string
  APPDATA?: string
}

/** Where the app keeps one journal per pi session. */
export function chatDir(env: PiChatEnv = process.env): string {
  const override = env.MT_USER_DATA_DIR?.trim() ?? ''
  const base = override.length > 0 ? override : join(env.APPDATA ?? '', 'MultiTerminals')
  return join(base, 'pi-chat')
}

/**
 * pi's own session ids, and the only shape this file will turn into a path.
 *
 * The id comes from pi rather than from the app, but this is the one place it becomes
 * a file name, and a separator or `..` in it would escape the journal directory. pi's
 * ids are 36-character UUID-shaped strings today; the cap is generous and still
 * bounded.
 */
const SESSION_ID = /^[A-Za-z0-9][A-Za-z0-9-]{0,127}$/

export function journalPath(dir: string, sessionId: string): string | null {
  return SESSION_ID.test(sessionId) ? join(dir, `${sessionId}.jsonl`) : null
}

/** A record as it appears in the journal: identity first, payload after. */
export interface JournalRecord {
  seq: number
  ts: number
  type: string
  [key: string]: unknown
}

/** One message as far as the snapshot filter needs it. */
interface SessionEntry {
  type?: string
  message?: { role?: string }
}

/**
 * Entries worth drawing.
 *
 * `system` messages carry the whole prompt and tool declarations (tens of kilobytes,
 * rewritten whenever a skill loads); the chat has no row for them, and the model and
 * thinking level are already in `model_change` / the snapshot's own fields. `custom`
 * entries are extension state and never entered the conversation. What remains is
 * what the transcript can actually show.
 */
export function isRenderableEntry(entry: unknown): boolean {
  if (entry === null || typeof entry !== 'object') return false
  const candidate = entry as SessionEntry
  switch (candidate.type) {
    case 'message':
      return candidate.message?.role !== 'system'
    case 'compaction':
    case 'branch_summary':
    case 'custom_message':
    case 'model_change':
    case 'thinking_level_change':
    case 'session_info':
      return true
    default:
      return false
  }
}

/** The renderable part of a snapshot, in the order pi has them. */
export function snapshotEntries(entries: readonly unknown[]): unknown[] {
  const kept: unknown[] = []
  for (const entry of entries) {
    if (isRenderableEntry(entry)) kept.push(entry)
  }
  return kept
}

/**
 * The newest entries that fit under `maxBytes`, and how many older ones were left out.
 *
 * A session that ran for days is tens of megabytes, and the snapshot is the only
 * history a follower can draw. Shipping the whole list is not an option; the bare
 * marker that used to ship instead left the chat blank on exactly those sessions.
 * The newest turn is the one a reader comes back for, so the tail is what stays;
 * everything older is still in pi's own session file.
 */
export function tailEntries(
  entries: readonly unknown[],
  maxBytes: number,
): { entries: unknown[]; omitted: number } {
  let total = 0
  let start = entries.length
  while (start > 0) {
    const size = (stringify(entries[start - 1])?.length ?? 0) + 1
    // The newest entry is always kept, even alone: `fitRecord` can still shave it,
    // while an empty tail is the blank transcript this function exists to avoid.
    if (total + size > maxBytes && start < entries.length) break
    total += size
    start -= 1
  }
  return { entries: entries.slice(start), omitted: start }
}

/**
 * A hard ceiling for one record.
 *
 * A bash result can be megabytes, and the journal is read into the renderer; the
 * session file remains the authoritative copy, so dropping most of one oversized
 * payload is a rendering decision, not data loss. The marker keeps the row honest.
 */
export const MAX_RECORD_BYTES = 256 * 1024

/**
 * The snapshot may be much larger: it is the whole history, not one event.
 *
 * Past this the snapshot keeps its newest entries instead (`tailEntries`): the cap
 * bounds what a face switch has to read, not what a reader can see.
 */
export const MAX_SNAPSHOT_BYTES = 8 * 1024 * 1024

/** How much of a single text field survives an oversized record. */
const KEPT_TEXT_CHARS = 8 * 1024

function stringify(value: unknown): string | null {
  try {
    return JSON.stringify(value)
  } catch {
    // A cyclic or otherwise unserialisable payload is not observable state.
    return null
  }
}

function shrinkText(value: string): string {
  if (value.length <= KEPT_TEXT_CHARS) return value
  const omitted = value.length - KEPT_TEXT_CHARS
  return `${value.slice(0, KEPT_TEXT_CHARS)}\n… ${omitted} characters truncated`
}

/**
 * Fit one record under `MAX_RECORD_BYTES` without mutating the caller's object.
 *
 * The first pass shrinks the fields that are text by nature (`text`, `thinking`,
 * `delta`, `content`, `result`, `partialResult`, `args`); if that is not enough, the
 * record degrades to its type and a byte count. The app can still say "something
 * happened here" instead of losing the event's position in the sequence.
 */
export function fitRecord(
  record: Record<string, unknown>,
  maxBytes = MAX_RECORD_BYTES,
): Record<string, unknown> {
  const serialized = stringify(record)
  if (serialized === null) {
    return { type: String(record.type ?? 'unknown'), truncated: true, unserialisable: true }
  }
  if (serialized.length <= maxBytes) return record

  const copy = JSON.parse(serialized) as Record<string, unknown>
  const shrink = (value: unknown): unknown => {
    if (typeof value === 'string') return shrinkText(value)
    if (Array.isArray(value)) return value.map(shrink)
    if (value !== null && typeof value === 'object') {
      const out: Record<string, unknown> = {}
      for (const [key, child] of Object.entries(value as Record<string, unknown>)) {
        out[key] = shrink(child)
      }
      return out
    }
    return value
  }
  for (const key of ['text', 'thinking', 'delta', 'content', 'result', 'partialResult', 'args']) {
    if (key in copy) copy[key] = shrink(copy[key])
  }
  copy.truncated = true

  const after = stringify(copy)
  if (after !== null && after.length <= maxBytes) return copy
  return {
    type: String(record.type ?? 'unknown'),
    truncated: true,
    bytes: serialized.length
  }
}

/** A delta, the one record kind that is worth merging before it hits the disk. */
function isTextDelta(record: Record<string, unknown>): boolean {
  return (
    record.type === 'text_delta' &&
    typeof record.messageId === 'string' &&
    typeof record.blockIndex === 'number' &&
    typeof record.channel === 'string' &&
    typeof record.delta === 'string'
  )
}

/**
 * Merge two adjacent deltas of the same block, or return null when they must stay
 * apart.
 *
 * pi emits one update per token; appending a line per token would turn a 2,000-token
 * answer into 2,000 fsync-sized writes. Merging here keeps the journal's shape
 * "roughly one record per frame", and the renderer's merge is idempotent either way.
 * The cap matches `MAX_RECORD_BYTES`'s spirit: a long run of deltas is split before
 * one line becomes the whole answer, so a reader tailing the file still sees progress.
 */
export function mergeDelta(
  previous: Record<string, unknown> | undefined,
  next: Record<string, unknown>,
): boolean {
  if (previous === undefined || !isTextDelta(previous) || !isTextDelta(next)) return false
  if (
    previous.messageId !== next.messageId ||
    previous.blockIndex !== next.blockIndex ||
    previous.channel !== next.channel
  ) {
    return false
  }
  const merged = `${String(previous.delta)}${String(next.delta)}`
  if (merged.length > KEPT_TEXT_CHARS) return false
  previous.delta = merged
  return true
}

type Timer = ReturnType<typeof setTimeout> & { unref?: () => void }

/** How long deltas may sit in memory before the next write. */
const FLUSH_MS = 50

/**
 * The journal writer: sequence numbers, delta merging, and a flush on a timer.
 *
 * Writes are synchronous on purpose. The file is small and the alternative — a
 * background queue that can outlive the session — would need its own shutdown
 * protocol. The timer only batches, and `close` flushes what it has.
 */
export class JournalWriter {
  private pending: Record<string, unknown>[] = []
  private timer: Timer | null = null
  private seq = 0
  private disabled = false
  private readonly path: string

  constructor(path: string) {
    this.path = path
  }

  /** Replace the journal with a fresh snapshot. Called on every `session_start`. */
  reset(meta: Record<string, unknown>, entries: readonly unknown[]): void {
    if (this.disabled) return
    this.cancelTimer()
    this.pending = []
    this.seq = 0
    try {
      mkdirSync(dirname(this.path), { recursive: true })
      // What the metadata and the JSON scaffolding leave of the cap; the slack
      // covers separators and the `seq`/`ts` `line` adds afterwards.
      const metaSize = stringify({ type: 'snapshot', ...meta })?.length ?? 0
      const budget = Math.max(1024, MAX_SNAPSHOT_BYTES - metaSize - 4096)
      const { entries: tail, omitted } = tailEntries(snapshotEntries(entries), budget)
      const header = this.line(
        {
          type: 'snapshot',
          ...meta,
          entries: tail,
          ...(omitted > 0 ? { truncated: true, omitted } : {})
        },
        MAX_SNAPSHOT_BYTES,
      )
      writeFileSync(this.path, `${header}\n`)
    } catch {
      this.disabled = true
    }
  }

  /** Queue one event. Merged with the previous delta when it is the same block. */
  push(record: Record<string, unknown>): void {
    if (this.disabled) return
    const previous = this.pending[this.pending.length - 1]
    if (mergeDelta(previous, record)) return
    this.pending.push(record)
    if (this.timer === null) {
      const timer: Timer = setTimeout(() => {
        this.timer = null
        this.flush()
      }, FLUSH_MS) as unknown as Timer
      timer.unref?.()
      this.timer = timer
    }
  }

  /** Write everything queued. Safe to call repeatedly; a failure disables the writer. */
  flush(): void {
    if (this.disabled || this.pending.length === 0) return
    const lines: string[] = []
    for (const record of this.pending.splice(0)) {
      lines.push(this.line(record))
    }
    try {
      appendFileSync(this.path, `${lines.join('\n')}\n`)
    } catch {
      this.disabled = true
    }
  }

  /** Flush the tail and stop the timer. The file stays; the app can still read it. */
  close(): void {
    this.cancelTimer()
    this.flush()
  }

  private cancelTimer(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer)
      this.timer = null
    }
  }

  private line(record: Record<string, unknown>, maxBytes = MAX_RECORD_BYTES): string {
    const seq = ++this.seq
    const ts = Date.now()
    // `seq`/`ts`/`type` win over anything the record carried: identity is the writer's job.
    return JSON.stringify({
      ...fitRecord(record, maxBytes),
      seq,
      ts,
      type: String(record.type ?? 'unknown')
    })
  }
}

/** What this extension needs from pi's context. Declared rather than imported. */
export interface PiChatContext {
  cwd?: string
  model?: { provider?: string; id?: string; modelId?: string; name?: string }
  thinkingLevel?: string
  sessionManager: {
    getSessionId(): string
    getSessionFile(): string | undefined
    getSessionName(): string | undefined
    getEntries(): readonly unknown[]
  }
}

/** What this extension needs from pi's `ExtensionAPI`. */
export interface PiChatApi {
  on(event: string, handler: (event: unknown, ctx: PiChatContext) => void): unknown
}

/** The state event mapping needs between calls. */
export interface MapperState {
  /** A local id for the assistant message currently streaming. */
  messageId: string
  /** Distinguishes two messages that share a timestamp. */
  messages: number
}

export function newMapperState(): MapperState {
  return { messageId: '', messages: 0 }
}

function textOf(content: unknown): string {
  if (typeof content === 'string') return content
  if (!Array.isArray(content)) return ''
  const parts: string[] = []
  for (const block of content) {
    if (block === null || typeof block !== 'object') continue
    const candidate = block as { type?: unknown; text?: unknown }
    if (candidate.type === 'text' && typeof candidate.text === 'string') parts.push(candidate.text)
  }
  return parts.join('\n')
}

function modelRecord(ctx: PiChatContext): Record<string, unknown> {
  const model = ctx.model
  return {
    provider: typeof model?.provider === 'string' ? model.provider : undefined,
    modelId:
      typeof model?.id === 'string'
        ? model.id
        : typeof model?.modelId === 'string'
          ? model.modelId
          : undefined,
    name: typeof model?.name === 'string' ? model.name : undefined,
    thinkingLevel: typeof ctx.thinkingLevel === 'string' ? ctx.thinkingLevel : undefined
  }
}

function sessionRecord(ctx: PiChatContext): Record<string, unknown> {
  let sessionFile: string | undefined
  let name: string | undefined
  try {
    sessionFile = ctx.sessionManager.getSessionFile()
    name = ctx.sessionManager.getSessionName()
  } catch {
    // A context pi has already replaced throws; the snapshot is still worth writing.
  }
  return {
    type: 'session',
    sessionId: safeSessionId(ctx),
    sessionFile,
    name,
    cwd: typeof ctx.cwd === 'string' ? ctx.cwd : undefined
  }
}

function safeSessionId(ctx: PiChatContext): string {
  try {
    return ctx.sessionManager.getSessionId()
  } catch {
    return ''
  }
}

/**
 * Turn one pi event into journal records.
 *
 * Pure and exported because the mapping is the part worth testing: a missed event
 * shows up as a gap in the transcript, and the shapes here are the wire contract the
 * renderer is written against. The caller supplies the current streaming message id
 * so deltas can be attributed without inventing a second message identity.
 */
export function eventRecords(
  name: string,
  event: unknown,
  state: MapperState,
  ctx: PiChatContext,
): Record<string, unknown>[] {
  const payload = (event ?? {}) as Record<string, unknown>
  switch (name) {
    case 'message_start': {
      const message = payload.message as { role?: string; timestamp?: number } | undefined
      if (message?.role === 'assistant') {
        state.messages += 1
        state.messageId = `${safeSessionId(ctx)}:${state.messages}`
        return [
          {
            type: 'message_start',
            messageId: state.messageId,
            role: 'assistant',
            timestamp: message.timestamp
          }
        ]
      }
      return []
    }
    case 'message_update': {
      const message = payload.message as
        | { role?: string; timestamp?: number; content?: unknown }
        | undefined
      if (message?.role !== 'assistant') return []
      const update = payload.assistantMessageEvent as
        | { type?: string; delta?: string; contentIndex?: number; content?: unknown }
        | undefined
      if (update === undefined) return []
      const index = typeof update.contentIndex === 'number' ? update.contentIndex : 0
      if (update.type === 'text_delta' && typeof update.delta === 'string') {
        return [
          {
            type: 'text_delta',
            messageId: state.messageId,
            blockIndex: index,
            channel: 'assistant',
            delta: update.delta
          }
        ]
      }
      if (update.type === 'thinking_delta' && typeof update.delta === 'string') {
        return [
          {
            type: 'text_delta',
            messageId: state.messageId,
            blockIndex: index,
            channel: 'reasoning',
            delta: update.delta
          }
        ]
      }
      if (update.type === 'text_end' || update.type === 'thinking_end') {
        const text = textOf(update.content)
        if (text.length === 0) return []
        return [
          {
            type: 'text_end',
            messageId: state.messageId,
            blockIndex: index,
            channel: update.type === 'text_end' ? 'assistant' : 'reasoning',
            text
          }
        ]
      }
      return []
    }
    case 'message_end': {
      const message = payload.message as { role?: string } | undefined
      if (message === undefined || message.role === 'system') return []
      const messageId = state.messageId
      state.messageId = ''
      return [{ type: 'message', messageId: messageId || undefined, message }]
    }
    case 'tool_execution_start':
      return [
        {
          type: 'tool_start',
          toolCallId: payload.toolCallId,
          toolName: payload.toolName,
          args: payload.args
        }
      ]
    case 'tool_execution_update':
      return [
        {
          type: 'tool_update',
          toolCallId: payload.toolCallId,
          partialResult: payload.partialResult
        }
      ]
    case 'tool_execution_end':
      return [
        {
          type: 'tool_end',
          toolCallId: payload.toolCallId,
          isError: payload.isError === true,
          durationMs: payload.durationMs,
          result: payload.result
        }
      ]
    case 'turn_start':
      return [{ type: 'turn_start' }]
    case 'turn_end':
      return [
        {
          type: 'turn_end',
          stopReason: (payload.message as { stopReason?: string } | undefined)?.stopReason
        }
      ]
    case 'agent_start':
      return [{ type: 'agent_start' }]
    case 'agent_end':
      return [{ type: 'agent_end', willRetry: payload.willRetry === true }]
    case 'agent_settled':
      return [{ type: 'agent_settled', aborted: payload.aborted === true }]
    case 'input':
      return [
        {
          type: 'input',
          text: typeof payload.text === 'string' ? payload.text : '',
          source: typeof payload.source === 'string' ? payload.source : 'interactive',
          images: Array.isArray(payload.images) ? payload.images.length : 0,
          streamingBehavior: payload.streamingBehavior
        }
      ]
    case 'queue_update':
      return [
        {
          type: 'queue',
          steering: Array.isArray(payload.steering) ? payload.steering : [],
          followUp: Array.isArray(payload.followUp) ? payload.followUp : []
        }
      ]
    case 'session_before_compact':
      return [{ type: 'compaction_start', reason: payload.reason }]
    case 'session_compact':
      return [
        {
          type: 'compaction_end',
          reason: payload.reason,
          summary: (payload.compactionEntry as { summary?: string } | undefined)?.summary
        }
      ]
    case 'session_compact_failed':
      return [
        {
          type: 'compaction_end',
          reason: payload.reason,
          aborted: payload.aborted === true,
          errorMessage: payload.errorMessage
        }
      ]
    case 'auto_retry_start':
      return [
        {
          type: 'retry',
          done: false,
          attempt: payload.attempt,
          maxAttempts: payload.maxAttempts,
          errorMessage: payload.errorMessage
        }
      ]
    case 'auto_retry_end':
      return [
        {
          type: 'retry',
          done: true,
          attempt: payload.attempt,
          success: payload.success === true,
          errorMessage: payload.finalError
        }
      ]
    case 'model_select':
      return [{ ...modelRecord(ctx), type: 'model' }]
    case 'thinking_level_select':
      return [{ ...modelRecord(ctx), type: 'model', thinkingLevel: payload.level }]
    case 'session_info_changed':
      return [{ ...sessionRecord(ctx), type: 'session' }]
    case 'session_shutdown':
      return [{ type: 'end' }]
    default:
      return []
  }
}

/**
 * The extension entry point.
 *
 * Each handler is wrapped because pi calls these synchronously inside its own event
 * dispatch: an exception here is not "the chat is missing a row", it is pi's run
 * failing. The wrapper's only job is to make that impossible.
 */
export default function multiTerminalsChat(pi: PiChatApi): void {
  const state = newMapperState()
  let writer: JournalWriter | null = null

  const emit = (name: string, event: unknown, ctx: PiChatContext): void => {
    try {
      for (const record of eventRecords(name, event, state, ctx)) writer?.push(record)
    } catch {
      // Mapping must never be the reason a pi run fails.
    }
  }

  const on = (name: string, handler: (event: unknown, ctx: PiChatContext) => void): void => {
    pi.on(name, (event, ctx) => {
      try {
        handler(event, ctx)
      } catch {
        // See above: an extension handler is not allowed to take pi down.
      }
    })
  }

  on('session_start', (_event, ctx) => {
    // A new, resumed, forked or reloaded session starts a new journal. The app sees
    // the file shrink / its first `seq` restart and rebuilds the transcript.
    const sessionId = safeSessionId(ctx)
    const path = journalPath(chatDir(), sessionId)
    if (path === null) {
      writer = null
      return
    }
    writer?.close()
    writer = new JournalWriter(path)
    let entries: readonly unknown[] = []
    try {
      entries = ctx.sessionManager.getEntries()
    } catch {
      // A replaced context: an empty snapshot is still a usable starting point.
    }
    writer.reset(
      {
        sessionId,
        sessionFile: (() => {
          try {
            return ctx.sessionManager.getSessionFile()
          } catch {
            return undefined
          }
        })(),
        cwd: ctx.cwd,
        ...(() => {
          const model = modelRecord(ctx)
          return {
            provider: model.provider,
            modelId: model.modelId,
            thinkingLevel: model.thinkingLevel
          }
        })()
      },
      entries,
    )
    writer.push(sessionRecord(ctx))
  })

  for (const name of [
    'message_start',
    'message_update',
    'message_end',
    'tool_execution_start',
    'tool_execution_update',
    'tool_execution_end',
    'turn_start',
    'turn_end',
    'agent_start',
    'agent_end',
    'agent_settled',
    'input',
    'queue_update',
    'session_before_compact',
    'session_compact',
    'session_compact_failed',
    'auto_retry_start',
    'auto_retry_end',
    'model_select',
    'thinking_level_select',
    'session_info_changed'
  ]) {
    on(name, (event, ctx) => emit(name, event, ctx))
  }

  on('session_shutdown', (_event, ctx) => {
    emit('session_shutdown', {}, ctx)
    writer?.close()
    writer = null
  })
}
