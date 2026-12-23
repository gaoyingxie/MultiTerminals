/**
 * The background subagents of `pi-subagents`, published into pi's RPC stream.
 *
 * # Why this exists
 *
 * In pi's TUI a running background agent is visible twice: the `agents` widget
 * above the editor and the `subagents` status line. An RPC client sees neither.
 * The widget is a component factory, which RPC mode ignores (its docs say only
 * string arrays survive), and the status line is a count with no identity or
 * clock. So after the turn that started five agents ended, the chat surface
 * showed no trace of the work still running — the same gap Claude's
 * `background_tasks_changed` filled for that agent.
 *
 * This extension listens on pi's shared event bus to what the subagent
 * extension emits and republishes the live roster as one `setStatus` line
 * under `mt-subagents`; `chat-rpc.ts` turns that line into
 * `ChatRpcState.backgroundTasks`, which is the strip above the composer.
 *
 * The event names and payloads are pinned to `@tintinweb/pi-subagents` 0.23.1
 * (what the user's `@ssk_dev/pi-subagents-lean` wraps, checked in
 * `~/.pi/agent/npm/node_modules`): `subagents:created` `{id, type,
 * description, isBackground}`, `subagents:started` `{id, type, description}`,
 * `subagents:completed` / `subagents:failed` with the final record, and
 * `subagents:disposed` on teardown. Orca's `orca-agent-status` extension is the
 * same design against newer event names; there is no protocol-level roster in
 * pi itself.
 *
 * Only background agents are tracked. `created` is emitted exactly for a spawn
 * with `run_in_background` (or a foreground agent handed to the background),
 * while `started` alone is a blocking call whose card is already in the
 * transcript — adding it here would show the same agent twice.
 *
 * # Injection
 *
 * Same path as `pi-chat.ts` and `pi-title.ts`: materialised into the app's own
 * data directory and passed as `-e <path>` on the command line of the RPC
 * process the app starts (`pi_status.rs`). Nothing is written to the user's pi
 * configuration, and a pi the user typed by hand runs unchanged.
 *
 * # Failure policy
 *
 * An extension that throws can take the agent's run down, and this one only
 * feeds a status strip. Every entry point is wrapped; a missing `pi.events`
 * (older pi, another subagent extension) simply means nothing is published.
 */

/** The status key `chat-rpc.ts` recognises. */
export const STATUS_KEY = 'mt-subagents'

/** One agent a person could still be waiting on. */
export interface SubagentEntry {
  id: string
  /** pi-subagents' type word (`scout`, `worker`, …). */
  type: string
  /** The 3–5 word label the model wrote for the tool call. */
  description: string
  /** When this view first saw the spawn, ms — the strip's clock. */
  startedAt: number
}

function recordOf(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function textOf(value: unknown): string {
  return typeof value === 'string' ? value.trim() : ''
}

/** pi-subagents uses `id`; the newer async events also carry `runId`. */
function idOf(record: Record<string, unknown>): string {
  const id = textOf(record.id)
  return id !== '' ? id : textOf(record.runId)
}

/**
 * The live roster, in spawn order.
 *
 * Each mutation returns whether anything a reader would notice changed, so the
 * caller only publishes on real transitions — a `started` for an agent already
 * on the list must not repaint the strip.
 */
export class BackgroundRoster {
  private readonly entries = new Map<string, SubagentEntry>()

  /** A background spawn, or a foreground agent handed to the background. */
  created(event: unknown, now = Date.now()): boolean {
    const record = recordOf(event)
    if (record === null || record.isBackground === false) return false
    const id = idOf(record)
    if (id === '') return false
    const type = textOf(record.type)
    const description = textOf(record.description)
    const existing = this.entries.get(id)
    if (existing !== undefined) {
      // A resumed or handed-over agent re-announces itself; keep the original
      // clock and only refresh labels that actually differ.
      const next: SubagentEntry = {
        ...existing,
        ...(type === '' ? {} : { type }),
        ...(description === '' ? {} : { description })
      }
      if (next.type === existing.type && next.description === existing.description) return false
      this.entries.set(id, next)
      return true
    }
    this.entries.set(id, { id, type: type === '' ? 'agent' : type, description, startedAt: now })
    return true
  }

  /**
   * A tracked agent moved from queued to running.
   *
   * Unknown ids are ignored on purpose: `started` also fires for blocking
   * calls, which the transcript already draws as a subagent card.
   */
  started(event: unknown): boolean {
    const record = recordOf(event)
    if (record === null) return false
    const id = idOf(record)
    const existing = id === '' ? undefined : this.entries.get(id)
    if (existing === undefined) return false
    const type = textOf(record.type)
    const description = textOf(record.description)
    const next: SubagentEntry = {
      ...existing,
      ...(type === '' ? {} : { type }),
      ...(description === '' ? {} : { description })
    }
    if (next.type === existing.type && next.description === existing.description) return false
    this.entries.set(id, next)
    return true
  }

  /** Both `completed` and `failed` end a row; the result stays in the tool call. */
  ended(event: unknown): boolean {
    const record = recordOf(event)
    const id = record === null ? '' : idOf(record)
    return id !== '' && this.entries.delete(id)
  }

  clear(): boolean {
    if (this.entries.size === 0) return false
    this.entries.clear()
    return true
  }

  list(): SubagentEntry[] {
    return [...this.entries.values()]
  }

  /** The `setStatus` text; an empty string means "nothing left, clear the line". */
  text(): string {
    const subagents = this.list()
    return subagents.length === 0 ? '' : JSON.stringify({ subagents })
  }
}

/** What this extension needs from pi's `ExtensionContext.ui`. */
export interface PiSubagentUi {
  setStatus?: (key: string, text: string | undefined) => void
}

export interface PiSubagentContext {
  ui?: PiSubagentUi
}

/** What this extension needs from pi's `ExtensionAPI`. */
export interface PiSubagentApi {
  events?: {
    on(event: string, handler: (data: unknown) => void): unknown
    emit?(event: string, data: unknown): unknown
  }
  on(event: string, handler: (event: unknown, ctx: PiSubagentContext) => void): unknown
  /**
   * The one channel an RPC client can drive this extension through: a slash
   * command executes immediately, even mid-stream, and never reaches the model
   * (`agent-session.prompt`). `chat-rpc.ts` sends `/mt-stop-subagent <id>`.
   */
  registerCommand?: (
    name: string,
    options: { description?: string; handler: (args: string, ctx: PiSubagentContext) => unknown }
  ) => unknown
}

/**
 * The extension entry point.
 *
 * `ui` only exists inside a session; it is captured on `session_start` and
 * refreshed on every tool execution, because pi replaces the context when a
 * session is reloaded. Until then the roster still accumulates — the next
 * transition publishes it.
 */
export default function multiTerminalsSubagents(pi: PiSubagentApi): void {
  const roster = new BackgroundRoster()
  let ui: PiSubagentUi | null = null
  let published: string | null = null

  const publish = (): void => {
    const text = roster.text()
    if (text === published) return
    published = text
    try {
      ui?.setStatus?.(STATUS_KEY, text === '' ? undefined : text)
    } catch {
      // A UI that has gone away must not take the run down.
    }
  }

  const listen = (name: string, handle: (event: unknown) => boolean): void => {
    try {
      pi.events?.on?.(name, (event) => {
        try {
          if (handle(event)) publish()
        } catch {
          // See the failure policy above.
        }
      })
    } catch {
      // An event bus this pi does not have; the strip simply stays empty.
    }
  }

  listen('subagents:created', (event) => roster.created(event))
  listen('subagents:started', (event) => roster.started(event))
  listen('subagents:completed', (event) => roster.ended(event))
  listen('subagents:failed', (event) => roster.ended(event))
  listen('subagents:disposed', () => roster.clear())


  // Stop one background agent on request from the chat strip.
  //
  // `subagents:rpc:stop` refuses only nested children and workflow-owned agents
  // (they belong to something that is waiting on them); a background agent the
  // main session spawned is top-level, so it is exactly what this may stop.
  // A bus without the channel, or an agent that already settled, leaves the row
  // in place — the reply is deliberately not awaited.
  let stops = 0
  const stopSubagent = (args: string): void => {
    const agentId = args.trim().split(/\s+/)[0] ?? ''
    if (agentId === '') return
    stops += 1
    try {
      pi.events?.emit?.('subagents:rpc:stop', { requestId: `mt-${Date.now()}-${stops}`, agentId })
    } catch {
      // See the failure policy above.
    }
  }
  try {
    pi.registerCommand?.('mt-stop-subagent', {
      description: 'Stop one background subagent (used by the chat strip)',
      handler: stopSubagent,
    })
  } catch {
    // An older pi without commands: the strip simply offers no stop control.
  }
  pi.on('session_start', (_event, ctx) => {
    ui = ctx.ui ?? null
    // A resumed or switched session starts without the old session's agents.
    roster.clear()
    publish()
  })
  pi.on('tool_execution_start', (_event, ctx) => {
    ui = ctx.ui ?? ui
  })
  pi.on('session_shutdown', () => {
    roster.clear()
    publish()
    ui = null
  })
}
