/**
 * The pi extension MultiTerminals loads into every pi tab it starts.
 *
 * # Why this file exists
 *
 * pi publishes its window title as `π - <session name> - <folder>`, and as
 * `π - <folder>` while the session has no name (`updateTerminalTitle()` in
 * `dist/modes/interactive/interactive-mode.js`). The name is the one the user gave
 * with `/name`; a session nobody named has none. So for the common case — a tab
 * with no `/name` — pi's title says only which folder the shell is in, and a
 * terminal that labels its tabs from that title ends up with six identical
 * `MultiTerminals` tabs.
 *
 * The name a pi session is actually *known by* is in the session file: the latest
 * `session_info` name, else the first user message. That is what pi's own resume
 * screen shows (`session.name ?? session.firstMessage` in its session selector) and
 * what `docs/guide.md` describes, and it never reaches the terminal title.
 *
 * MultiTerminals could go looking for that file itself, but a folder can hold
 * several live pi sessions (this project's own workspace does) and a session file
 * carries no pid, so the app would have to *guess* which file belongs to which tab.
 * This extension needs no guess: pi runs it inside exactly one session, so it can
 * republish that session's own title — `π - <name or first user message>` — and the
 * app's existing OSC 0 parsing draws it (`crates/mt-gpui-terminal/src/agent_state.rs`).
 *
 * Nothing here reads or writes the user's pi configuration: the file is written by
 * the app to its own data directory and loaded with `-e <path>` on the command line
 * of the tabs the app starts (`crates/mt-core/src/pi_title.rs`, `pty_create`).
 *
 * # What it deliberately does not do
 *
 * A session with no name and no user message yet publishes nothing, so pi's own
 * `π - <folder>` stands and the app keeps showing the folder name. A title invented
 * for an empty session would be a label claiming work that has not happened.
 *
 * # Naming the session
 *
 * pi names a session only when the user runs `/name`; its resume list falls back to
 * the first user message. That fallback is what this extension republishes, but a
 * first prompt is a request, not a name ("fix the tab title" reads as a task, and
 * every session in a list is a task). So when the first user message arrives in a
 * session that has no name, this extension asks the session's own model for a
 * short noun phrase and calls `pi.setSessionName`, which persists the name in the
 * session file and emits `session_info_changed`. Everything downstream already
 * follows that event: the terminal title, the chat tab (`pi-chat.ts`), and pi's
 * own resume list.
 *
 * It asks once per session. A session that already has a name at start (a resumed
 * one, or one the user named in the terminal) is never asked, and a `/name` issued
 * while the model is answering wins: the name is read again before it is written.
 * A fixed-title bot Main session (`MT_BOT_SESSION_ROLE=main`) is never asked either.
 * The call goes through `ctx.modelRegistry.complete` — the same provider,
 * credentials and model the session already uses — and every failure is swallowed:
 * the tab keeps the first-message fallback, which is exactly what it had before.
 *
 * # The second question it answers: which session this is
 *
 * A pi tab has to come back into its session after a reboot, the way a claude tab does
 * (`crates/mt-core/src/pi_session.rs`). pi cannot be asked from the outside — its session
 * files carry no pid, so with two pi tabs in one folder the app would be guessing. This
 * extension is inside exactly one session, so it is the one thing that can answer: on
 * every `session_start` it writes `<app data>/pi-sessions/<pid>.json` naming the session
 * (`getSessionId()`), and removes that file on `session_shutdown`. The app then walks the
 * process table down from the tab's pty, finds the pi process, and reads the record.
 *
 * Every `session_start` matters: `/resume`, `/new` and `/fork` replace the session this
 * process is in, and the record is rewritten so the tab is remembered as the conversation
 * it is actually having — not the one it was opened with.
 */

import { mkdirSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

/** pi's own product prefix, in the shape the app's title parser expects. */
const APP_TITLE = 'π'

/**
 * Longest title this extension will publish, ellipsis included.
 *
 * The app's own limit is tighter (`MAX_LABEL_CHARS` = 60 in
 * `crates/mt-gpui-terminal/src/agent_state.rs`) and it ellipsizes every label it draws, so this is
 * only a bound on what travels through an OSC 0 sequence: a first message can be a
 * pasted document, and an escape sequence is the wrong place to carry one.
 */
const MAX_TITLE_CHARS = 160

/**
 * Longest name this extension will write back into the session.
 *
 * pi's own names can be any length (`session_info` is not bounded); this is what
 * a tab strip can show before the app ellipsizes it, and a name that overflows
 * every surface is not a name. The cut is at a word boundary.
 */
const MAX_NAME_CHARS = 80

/** What the session's model is asked for. The language rule matters more than the rest. */
const NAME_PROMPT =
  'You are naming a coding session so it can be picked out of a list of sessions. ' +
  'Reply with the title only: a short noun phrase of two to five words in the language ' +
  'the user wrote in, leading with the most specific thing they named (a file, ' +
  'component, feature, error or issue). No request verbs (fix, add, check, investigate, ' +
  'implement, refactor), no quotes, no trailing punctuation, no explanation.'

/**
 * How long after a session starts to republish the title anyway.
 *
 * pi writes its own title at points this file cannot pre-empt: on bind
 * (`interactive-mode.js`, `updateTerminalTitle()` at the end of the session bind),
 * and again on Windows once the extension-package update check settles — always, not
 * only when there is an update, so that repaint lands *after* `session_start` and
 * puts back the folder-only form. These are the moments we re-assert over it; the
 * last one covers an npm check on a slow network. Each is one escape sequence when
 * the title did not move, and the timers are unref'd so an idle pi never waits on
 * them to exit.
 */
const REPUBLISH_MS = [1200, 4000, 9000]

/**
 * A republish timer, in the one shape this file needs from a Node `Timeout`.
 *
 * Not `number` and not `Timeout`: the module runs under pi (Node, `unref` exists) and
 * under `node --experimental-strip-types` in the tests, and the extension must not
 * depend on either type library to be loadable.
 */
type RepublishTimer = ReturnType<typeof setTimeout> & { unref?: () => void }

/** One session entry, as far as a title needs it. */
export interface PiSessionEntry {
  type?: string
  message?: { role?: string; content?: unknown }
}

/** The part of pi's extension context this file uses. */
export interface PiTitleContext {
  ui: { setTitle(title: string): void }
  sessionManager: {
    getSessionId(): string
    getSessionName(): string | undefined
    getEntries(): readonly PiSessionEntry[]
  }
  /** The session's model, as pi's context exposes it (a live getter). */
  model?: unknown
  /** The provider registry; `streamSimple` (or `complete`) runs one request with the session's own auth. */
  modelRegistry?: {
    streamSimple?(
      model: unknown,
      context: {
        systemPrompt?: string
        messages: { role: 'user'; content: string; timestamp: number }[]
      },
      options?: { maxTokens?: number; temperature?: number }
    ): { result(): Promise<{ content?: unknown }> }
    complete?(
      model: unknown,
      context: {
        systemPrompt?: string
        messages: { role: 'user'; content: string; timestamp: number }[]
      },
      options?: { maxTokens?: number; temperature?: number }
    ): Promise<{ content?: unknown }>
  }
}

/** The part of pi's `ExtensionAPI` this file uses. */
export interface PiExtensionApi {
  on(event: string, handler: (event: unknown, ctx: PiTitleContext) => void): unknown
  /** Persists the name in the session file and emits `session_info_changed`. */
  setSessionName?(name: string): void
}

/**
 * The text blocks of one message, joined the way pi's session list joins them
 * (`extractTextContent` in `session-manager.js`).
 */
function textOf(content: unknown): string {
  if (typeof content === 'string') return content
  if (!Array.isArray(content)) return ''
  const parts: string[] = []
  for (const block of content) {
    if (block === null || typeof block !== 'object') continue
    const candidate = block as { type?: unknown; text?: unknown }
    if (candidate.type === 'text' && typeof candidate.text === 'string') parts.push(candidate.text)
  }
  return parts.join(' ')
}

/**
 * One line, trimmed, bounded — what a tab strip can wear.
 *
 * Control characters become spaces rather than being dropped: pi's resume list does
 * the same (`normalizedMessage = (name ?? firstMessage).replace(/[\x00-\x1f\x7f]/g, ' ')`),
 * and a multi-line prompt pasted as a first message is the normal case, not the
 * exception.
 */
export function normalizeTitle(text: string): string {
  const flat = text
    .replace(/[\u0000-\u001f\u007f-\u009f]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
  if (flat.length <= MAX_TITLE_CHARS) return flat
  return `${flat.slice(0, MAX_TITLE_CHARS - 1)}…`
}

/**
 * A model's answer turned into a session name, or '' when it is not one.
 *
 * Models decorate: a heading, a `Title:` or `name:` prefix, wrapping quotes, a second
 * line of explanation. The first non-empty line is the answer; the rest is
 * dropped. A leaked reasoning marker means the model did not answer at all.
 */
export function cleanSessionName(raw: string): string {
  const first =
    raw
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line !== '') ?? ''
  let name = normalizeTitle(first)
  // Repeated because the decorations stack: `**Title: "x"**` is one answer.
  for (;;) {
    const next = name
      .replace(/^(\*\*|__)(.*?)\1$/, '$2')
      .replace(/^#{1,6}\s*/, '')
      .replace(/^(?:title|name|session name|标题|名称)\s*[:：]\s*/i, '')
      .replace(/^["'`「『《]+/, '')
      .replace(/["'`」』》]+$/, '')
      .trim()
    if (next === name) break
    name = next
  }
  if (name === '') return ''
  if (/^[◁<]think[▷>]/i.test(name)) return ''
  if (name.length <= MAX_NAME_CHARS) return name
  const cut = name.slice(0, MAX_NAME_CHARS)
  const boundary = cut.lastIndexOf(' ')
  return (boundary >= Math.floor(MAX_NAME_CHARS / 2) ? cut.slice(0, boundary) : cut).trim()
}

/**
 * The first user message in a session, or null while there is none.
 *
 * This is pi's own fallback for a session nobody named — see `buildSessionInfo` in
 * `session-manager.js`. Empty text (a message with no text block, such as an image
 * alone) does not count: it would label the tab with nothing.
 */
export function firstUserText(entries: readonly PiSessionEntry[]): string | null {
  for (const entry of entries) {
    if (entry.type !== 'message') continue
    const message = entry.message
    if (message === undefined || message.role !== 'user') continue
    const text = normalizeTitle(textOf(message.content))
    if (text.length > 0) return text
  }
  return null
}

/**
 * The title published to the terminal.
 *
 * Exactly pi's own shape minus the folder: `π - <title>`. The app strips the `π - `
 * prefix and takes the rest as the tab's label, so the folder is left out on
 * purpose — it is already the label's fallback, and repeating it here would make a
 * task called `Fix MultiTerminals` indistinguishable from the folder name.
 */
export function terminalTitle(title: string): string {
  return `${APP_TITLE} - ${title}`
}
/** The environment variables this file reads. Declared here to stay off Node's types. */
export interface PiEnv {
  MT_USER_DATA_DIR?: string
  MT_BOT_SESSION_ROLE?: string
  APPDATA?: string
}

/**
 * Whether the host app owns this session's title.
 *
 * A bot's Main Coordinator thread is pinned to "Main" by the app; the model must
 * not be asked for a name that the app would then reject as a rename.
 */
export function sessionTitleIsFixed(env: PiEnv = process.env): boolean {
  return env.MT_BOT_SESSION_ROLE?.trim().toLowerCase() === 'main'
}

/**
 * Where the app keeps one record per pi process.
 *
 * The extension itself is materialised in the app's own data directory and loaded from
 * there by absolute path (`crates/mt-core/src/pi_title.rs`), and this is that directory's
 * `pi-sessions/` — the folder `crates/mt-core/src/pi_session.rs` reads. `MT_USER_DATA_DIR` is
 * honoured because that is how the app itself chooses its data directory: a harness
 * points a whole run somewhere else, and a record written to the real folder would be
 * invisible to the app under test.
 */
export function recordDir(env: PiEnv = process.env): string {
  const override = env.MT_USER_DATA_DIR?.trim() ?? ''
  const base = override.length > 0 ? override : join(env.APPDATA ?? '', 'MultiTerminals')
  return join(base, 'pi-sessions')
}

/**
 * When this pi process started, in ms since the epoch.
 *
 * `uptime()` is the only start time Node offers, and it is a monotonic clock read a few
 * milliseconds after the process was created: against the kernel's answer it is the same
 * instant to well within a second, which is what the app's ten-second window around it
 * is for (`pi_session.rs`). The app needs it so a record left behind by an earlier
 * process that had this pid is not read as this one's.
 */
export function processStartedAt(): number {
  return Math.round(Date.now() - process.uptime() * 1000)
}

/**
 * Write down which session this process is in, for the app to read after a reboot.
 *
 * Every failure is swallowed on purpose: this is a convenience for the NEXT boot, and a
 * read-only profile or a policy must not turn into a pi that will not start. The cost of
 * a lost record is that the tab comes back as a fresh session — which is exactly what it
 * did before this existed.
 */
export function rememberSession(
  dir: string,
  pid: number,
  sessionId: string,
  startedAt: number,
): void {
  try {
    mkdirSync(dir, { recursive: true })
    writeFileSync(join(dir, `${pid}.json`), JSON.stringify({ sessionId, startedAt }))
  } catch {
    // See above: no record this boot.
  }
}

/**
 * Remove this process's record — a pi that has exited is not in a session any more, and
 * a record for a dead pid is the one thing that could be mistaken for another process.
 */
export function forgetSession(dir: string, pid: number): void {
  try {
    rmSync(join(dir, `${pid}.json`), { force: true })
  } catch {
    // Harmless: the app refuses a record whose start time is not a live process's.
  }
}

/**
 * The extension entry point: the terminal title in step with the session, and the
 * session this process is in written down where the app can find it after a reboot.
 */
export default function multiTerminalsTitle(pi: PiExtensionApi): void {
  // Resolved once: the FIRST user message never changes, and re-reading a whole
  // session's entries on every message is exactly the cost pi avoids by caching.
  let firstText: string | null = null
  let firstTextResolved = false
  let published = ''
  /** One naming request per session; a failed answer keeps the first-message title. */
  let nameAttempted = false

  /**
   * Publish the session's title, unless it is already the one we published.
   *
   * `force` is for the timed passes: they exist precisely because pi wrote its own
   * title over ours, so skipping the write on "unchanged since we last published"
   * would leave the overwritten one in place. The dedupe is a guard against writing
   * once per message, not a claim about what the terminal currently shows — pi gives
   * an extension no way to read the terminal title back.
   */
  const publish = (ctx: PiTitleContext, force = false): void => {
    const name = ctx.sessionManager.getSessionName()?.trim()
    let title = name !== undefined && name.length > 0 ? normalizeTitle(name) : null

    if (title === null) {
      if (!firstTextResolved) {
        firstText = firstUserText(ctx.sessionManager.getEntries())
        firstTextResolved = firstText !== null
      }
      title = firstText
    }

    if (title === null || title.length === 0) return
    const next = terminalTitle(title)
    if (!force && next === published) return
    published = next
    ctx.ui.setTitle(next)
  }

  /**
   * Timers from the current session, so a replaced session's timers can be dropped.
   *
   * pi invalidates the extension context of a session it replaces — `/resume`, `/new`,
   * `/fork`, `/reload` — and reading `ctx.sessionManager` through the old one throws
   * "This extension ctx is stale after session replacement or reload". From inside a
   * bare timer callback nothing catches that, so the throw left pi entirely: picking
   * another session in a tab this app started killed pi (measured 2026-10-28, an
   * uncaught `assertActive` at `publish` → `Timeout._onTimeout`). The timers are
   * therefore owned by the session that scheduled them and cancelled with it.
   */
  const republishers: RepublishTimer[] = []

  const stopRepublishers = (): void => {
    for (const timer of republishers.splice(0)) clearTimeout(timer)
  }

  pi.on('session_start', (_event, ctx) => {
    // A resumed, new, forked or reloaded session starts over: the previous session's
    // answer must not stand, its timers must not fire into a context pi has already
    // invalidated, and the title has to be published again because this is a new run.
    stopRepublishers()
    firstText = null
    firstTextResolved = false
    published = ''
    nameAttempted = false
    // Which session this process is in, for the app to remember. Wrapped because a
    // context pi has already replaced throws ("…stale after session replacement"), and
    // an uncaught throw in here would take pi down with it.
    try {
      rememberSession(recordDir(), process.pid, ctx.sessionManager.getSessionId(), processStartedAt())
    } catch {
      // No record this boot: the tab comes back as a fresh session, which is what it
      // did before this existed.
    }
    publish(ctx)
    for (const ms of REPUBLISH_MS) {
      const timer: RepublishTimer = setTimeout(() => {
        // Cleared timers can still be sitting in the event loop — `stopRepublishers`
        // removes them from the list first, so "not mine any more" is exactly this.
        if (!republishers.includes(timer)) return
        try {
          publish(ctx, true)
        } catch {
          // A session pi replaced without a `session_shutdown` we saw (`/reload`
          // re-runs this module, and the timers stay behind in the old one): the
          // title now belongs to the new session, and this timer has nothing to say.
        }
      }, ms) as unknown as RepublishTimer
      timer.unref?.()
      republishers.push(timer)
    }
  })

  // pi closes the current session before it opens the next one, so this is where a
  // resume/new/fork normally drops the timers that would otherwise outlive it — and
  // where the record that named that session goes with it (a `session_start` for the
  // next one writes a fresh record a moment later; a pi that is quitting leaves none).
  pi.on('session_shutdown', () => {
    stopRepublishers()
    forgetSession(recordDir(), process.pid)
  })

  // `/name`, and a name cleared back to the default.
  pi.on('session_info_changed', (_event, ctx) => publish(ctx))

  /**
   * Ask the session's own model to name it, once, then let pi persist the answer.
   *
   * Nothing here may reject into pi: a provider error, a build without
   * `setSessionName`, or a context replaced mid-request all mean the session
   * keeps its first-message title.
   */
  const nameSession = (text: string, ctx: PiTitleContext): void => {
    if (nameAttempted) return
    if (sessionTitleIsFixed()) return
    const existing = ctx.sessionManager.getSessionName()?.trim()
    if (existing !== undefined && existing !== '') return
    if (text === '' || text.startsWith('/')) return
    const model = ctx.model
    const registry = ctx.modelRegistry
    const setName = pi.setSessionName
    if (model === undefined || registry === undefined || typeof setName !== 'function') return
    const request = {
      systemPrompt: NAME_PROMPT,
      messages: [{ role: 'user' as const, content: text.slice(0, 4_000), timestamp: Date.now() }]
    }
    // 1024 tokens and no explicit temperature: reasoning models can spend
    // several hundred tokens thinking before emitting the title, and strict
    // providers (e.g. Kimi / thinking gateways) reject `temperature: 0`.
    const options = { maxTokens: 1024 }
    const answerPromise =
      typeof registry.streamSimple === 'function'
        ? Promise.resolve().then(() => registry.streamSimple!(model, request, options).result())
        : typeof registry.complete === 'function'
          ? Promise.resolve().then(() => registry.complete!(model, request, options))
          : null
    if (answerPromise === null) return
    nameAttempted = true
    const sessionId = ctx.sessionManager.getSessionId()
    void answerPromise
      .then((answer) => {
        try {
          const name = cleanSessionName(textOf(answer.content))
          if (name === '') return
          // The user may have named it while the model answered, and `/new`,
          // `/resume` or `/fork` may have replaced the session. Either outranks
          // this answer — the old context's reads throw, which is the same skip.
          if (ctx.sessionManager.getSessionId() !== sessionId) return
          const current = ctx.sessionManager.getSessionName()?.trim()
          if (current !== undefined && current !== '') return
          setName.call(pi, name)
        } catch {
          // A replaced session names itself; this answer was about the old one.
        }
      })
      .catch(() => undefined)
  }

  pi.on('message_end', (event, ctx) => {
    publish(ctx)
    // The first user message is the request the session is about; later ones do
    // not rename it. `nameSession` asks once and `publish` dedupes its writes.
    const message = (event as { message?: { role?: unknown; content?: unknown } } | undefined)?.message
    if (message?.role !== 'user' || nameAttempted) return
    nameSession(normalizeTitle(textOf(message.content)), ctx)
  })
}
