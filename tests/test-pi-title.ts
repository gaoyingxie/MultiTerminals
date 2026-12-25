/**
 * Unit checks for `extensions/pi-title.ts`, the pi extension this app loads into
 * every pi tab it starts.
 *
 * The module is pure apart from `ctx.ui.setTitle` and the unref'd republish timers,
 * so a fake `pi` and a fake context pin the behaviour without a running pi. What
 * matters is the contract the app's tab labels rest on: the title is `π - <task>`
 * — the shape `crates/mt-gpui-terminal/src/agent_state.rs` parses — and it
 * comes from the session name, else the first user message, which is exactly what
 * pi's own resume list shows. A session with neither publishes nothing, so pi's
 * `π - <folder>` stands and the tab keeps its folder name instead of inventing a task.
 *
 * The second half is the record that lets a pi tab come back into its session after a
 * reboot (`crates/mt-core/src/pi_session.rs`): `<data dir>/pi-sessions/<pid>.json`,
 * written on every `session_start` and removed on `session_shutdown`. The run points
 * `MT_USER_DATA_DIR` at a throwaway directory first — the same override the app honours
 * and the e2e harness uses — so nothing lands in the real profile.
 *
 * Run: node --experimental-strip-types tests/test-pi-title.ts
 */

import assert from 'node:assert/strict'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import multiTerminalsTitle, {
  cleanSessionName,
  firstUserText,
  forgetSession,
  normalizeTitle,
  processStartedAt,
  recordDir,
  rememberSession,
  terminalTitle,
  type PiExtensionApi,
  type PiSessionEntry,
  type PiTitleContext,
} from '../extensions/pi-title.ts'
import { check, passedCount } from './check.ts'

/** pi's own id shape, so a record in these checks looks like a real one. */
const SESSION_ID = '01a17c10-face-76ed-b4d0-0a0bf6290086'

// Every `session_start` in this file writes a record, so the directory is redirected
// before the first one: a test that littered the developer's profile would be a bug.
const dataDir = mkdtempSync(join(tmpdir(), 'mt-pi-title-'))
process.env.MT_USER_DATA_DIR = dataDir
const recordFile = (pid: number): string => join(recordDir(), `${pid}.json`)

// ------------------------------------------------------------------ flattening
console.log('\n[flatten] one bounded line, like pi\'s own session list')

check('a pasted multi-line prompt becomes one line', () => {
  assert.equal(normalizeTitle('fix the title\r\n\n  please  \t now '), 'fix the title please now')
})

check('control characters become spaces, they are not dropped', () => {
  // pi normalises the same way before it shows a session (`session-selector.js`):
  // removing them would glue two words together.
  assert.equal(normalizeTitle('a\u0000b'), 'a b')
  assert.equal(normalizeTitle('a\u001bb'), 'a b')
})

check('a document-length first message is cut, ellipsis included', () => {
  const long = normalizeTitle('x'.repeat(1000))
  assert.equal(long.length, 160)
  assert.ok(long.endsWith('…'))
})

// -------------------------------------------------------------- first user text
console.log('\n[first message] the name pi\'s resume list would show')

const user = (content: unknown): PiSessionEntry => ({ type: 'message', message: { role: 'user', content } })
const assistant = (content: unknown): PiSessionEntry => ({ type: 'message', message: { role: 'assistant', content } })

check('the first user message wins over later ones', () => {
  assert.equal(firstUserText([user('one'), assistant('hi'), user('two')]), 'one')
})

check('text blocks are joined the way pi joins them', () => {
  const entries = [user([{ type: 'text', text: 'first' }, { type: 'text', text: 'second' }])]
  assert.equal(firstUserText(entries), 'first second')
})

check('a message with no text (an image alone) does not name the session', () => {
  const entries = [{ type: 'message', message: { role: 'user', content: [{ type: 'image' }] } }, user('')]
  assert.equal(firstUserText(entries), null)
})

check('an empty session has no title', () => {
  assert.equal(firstUserText([]), null)
})

// ------------------------------------------------------------------ the title
console.log('\n[title] π - <task>, with no folder to strip')

check('the published title is pi\'s shape minus the folder', () => {
  assert.equal(terminalTitle('fix the title'), 'π - fix the title')
})

// ------------------------------------------------------------- the extension
console.log('\n[extension] what a running pi would publish')

/**
 * A pi stub: it runs the extension once and lets a check fire one of the events it
 * registered, in order, and read back every title it published.
 */
function recordingPi(): {
  fire: (event: string, ctx: PiTitleContext, payload?: unknown) => void
  titles: () => string[]
  names: () => string[]
} {
  const handlers = new Map<string, (event: unknown, ctx: PiTitleContext) => void>()
  const titles: string[] = []
  const names: string[] = []
  const api: PiExtensionApi = {
    on(event, handler) {
      handlers.set(event, handler)
      return () => handlers.delete(event)
    },
    setSessionName(name) {
      names.push(name)
    },
  }
  multiTerminalsTitle(api)
  return {
    fire(event, ctx, payload = {}) {
      const handler = handlers.get(event)
      assert.ok(handler, `the extension does not listen for ${event}`)
      // The model and its registry ride on the context: the naming path reads
      // them from there, and the existing checks simply leave them out.
      handler(payload, { ...ctx, ui: { setTitle: (title: string) => titles.push(title) } })
    },
    titles: () => titles,
    names: () => names,
  }
}

/** A context stub whose session a check can rewrite between events. */
function session(
  entries: PiSessionEntry[],
  name?: string,
  id: string = SESSION_ID,
): PiTitleContext {
  return {
    ui: { setTitle: () => {} },
    sessionManager: { getSessionId: () => id, getSessionName: () => name, getEntries: () => entries },
  }
}

check('an unrenamed session is named by its first user message', () => {
  const pi = recordingPi()
  pi.fire('session_start', session([user('reply with PONG and nothing else')]))
  assert.deepEqual(pi.titles(), ['π - reply with PONG and nothing else'])
})

check('a renamed session is named by the rename', () => {
  const pi = recordingPi()
  pi.fire('session_start', session([user('one')], 'my task'))
  assert.deepEqual(pi.titles(), ['π - my task'])
})

check('/name republishes without a restart', () => {
  const pi = recordingPi()
  pi.fire('session_start', session([user('one')]))
  pi.fire('session_info_changed', session([user('one')], 'renamed'))
  assert.deepEqual(pi.titles(), ['π - one', 'π - renamed'])
})

check('an empty session publishes nothing at all', () => {
  // Nothing to say yet: pi's own `π - <folder>` stands and the tab keeps its folder.
  const pi = recordingPi()
  pi.fire('session_start', session([]))
  assert.deepEqual(pi.titles(), [])
})

check('a repeated message does not republish the same title', () => {
  const pi = recordingPi()
  const ctx = session([user('one')])
  pi.fire('session_start', ctx)
  pi.fire('message_end', ctx)
  assert.equal(pi.titles().length, 1)
})

check('the first user message is read once, not per message', () => {
  // `getEntries()` copies the whole session, so re-reading it on every message is the
  // cost this extension exists to avoid — the first message never changes.
  let reads = 0
  const entries = [user('one'), assistant('hi')]
  const pi = recordingPi()
  pi.fire('session_start', {
    ui: { setTitle: () => {} },
    sessionManager: {
      getSessionId: () => SESSION_ID,
      getSessionName: () => undefined,
      getEntries: () => {
        reads += 1
        return entries
      },
    },
  })
  pi.fire('message_end', session(entries))
  assert.equal(reads, 1)
})

// -------------------------------------------------------------------- naming
console.log('\n[naming] the first prompt asks pi\'s own model for a title')

const flush = (): Promise<void> => new Promise((resolve) => setImmediate(resolve))

check('a plain answer is already a name', () => {
  assert.equal(cleanSessionName('tab title generation'), 'tab title generation')
})

check('decorations and trailing explanation are stripped', () => {
  assert.equal(
    cleanSessionName('**Title: "token checks in the login flow"**\n\nThis names the session.'),
    'token checks in the login flow',
  )
})

check('a leaked reasoning marker is not a name', () => {
  assert.equal(cleanSessionName('◁think▷ the user wants a title'), '')
})

check('a long name is cut at a word boundary', () => {
  const name = cleanSessionName(`${'a '.repeat(60)}end`)
  assert.ok(name.length <= 80, name)
  assert.ok(!name.endsWith(' '), name)
})

/** A context whose model answers one request, recording what it was asked. */
function naming(
  entries: PiSessionEntry[],
  answer: string,
  options: { name?: string; id?: string } = {},
): {
  ctx: PiTitleContext
  calls: { system: string; prompt: string }[]
  renamed: (name: string | undefined) => void
  replaced: (id: string) => void
} {
  let name = options.name
  let id = options.id ?? SESSION_ID
  const calls: { system: string; prompt: string }[] = []
  const ctx: PiTitleContext = {
    ui: { setTitle: () => {} },
    sessionManager: {
      getSessionId: () => id,
      getSessionName: () => name,
      getEntries: () => entries,
    },
    model: { provider: 'test', id: 'test-model' },
    modelRegistry: {
      complete: async (_model, context) => {
        const message = context.messages[0]
        calls.push({
          system: context.systemPrompt ?? '',
          prompt: typeof message?.content === 'string' ? message.content : '',
        })
        return { content: [{ type: 'text', text: answer }] }
      },
    },
  }
  return {
    ctx,
    calls,
    renamed: (next) => {
      name = next
    },
    replaced: (next) => {
      id = next
    },
  }
}

{
  const pi = recordingPi()
  const namingCtx = naming([user('change the tab title to the generated one')], 'tab title generation')
  pi.fire('session_start', namingCtx.ctx)
  pi.fire('message_end', namingCtx.ctx, {
    type: 'message_end',
    message: { role: 'user', content: 'change the tab title to the generated one' },
  })
  await flush()
  check('the first prompt is the description the model is asked about', () => {
    assert.equal(namingCtx.calls.length, 1)
    assert.equal(namingCtx.calls[0]?.prompt, 'change the tab title to the generated one')
    assert.match(namingCtx.calls[0]?.system ?? '', /language the user wrote in/)
  })
  check('the answer is written as the session name', () => {
    assert.deepEqual(pi.names(), ['tab title generation'])
  })
  pi.fire('message_end', namingCtx.ctx, {
    type: 'message_end',
    message: { role: 'user', content: 'the second sentence' },
  })
  await flush()
  check('later prompts do not ask again', () => {
    assert.equal(namingCtx.calls.length, 1)
  })
}

{
  const pi = recordingPi()
  const namingCtx = naming([user('one')], 'auto name', { name: 'a hand-typed name' })
  pi.fire('session_start', namingCtx.ctx)
  pi.fire('message_end', namingCtx.ctx, { message: { role: 'user', content: 'one' } })
  await flush()
  check('a session that already has a name is not asked', () => {
    assert.equal(namingCtx.calls.length, 0)
    assert.deepEqual(pi.names(), [])
  })
}

{
  const previousRole = process.env.MT_BOT_SESSION_ROLE
  process.env.MT_BOT_SESSION_ROLE = 'main'
  try {
    const pi = recordingPi()
    const namingCtx = naming([user('one')], 'auto name')
    pi.fire('session_start', namingCtx.ctx)
    pi.fire('message_end', namingCtx.ctx, { message: { role: 'user', content: 'one' } })
    await flush()
    check('the fixed-title Main session is never auto-named', () => {
      assert.equal(namingCtx.calls.length, 0)
      assert.deepEqual(pi.names(), [])
    })
  } finally {
    if (previousRole === undefined) delete process.env.MT_BOT_SESSION_ROLE
    else process.env.MT_BOT_SESSION_ROLE = previousRole
  }
}

{
  const pi = recordingPi()
  const namingCtx = naming([user('/compact')], 'auto name')
  pi.fire('session_start', namingCtx.ctx)
  pi.fire('message_end', namingCtx.ctx, { message: { role: 'user', content: '/compact' } })
  await flush()
  check('a slash command is not a description', () => {
    assert.equal(namingCtx.calls.length, 0)
  })
}

{
  const pi = recordingPi()
  const namingCtx = naming([user('one')], 'auto name')
  pi.fire('session_start', namingCtx.ctx)
  pi.fire('message_end', namingCtx.ctx, { message: { role: 'user', content: 'one' } })
  // The user names it in the terminal while the model is still answering.
  namingCtx.renamed('a hand-typed name')
  await flush()
  check('a name given while the model answers wins', () => {
    assert.deepEqual(pi.names(), [])
  })
}

{
  const pi = recordingPi()
  const namingCtx = naming([user('one')], 'auto name')
  pi.fire('session_start', namingCtx.ctx)
  pi.fire('message_end', namingCtx.ctx, { message: { role: 'user', content: 'one' } })
  // `/new` or `/resume` replaced the session before the answer arrived.
  namingCtx.replaced('01a17c10-face-76ed-b4d0-0a0bf6299999')
  await flush()
  check('a replaced session is not named by the old answer', () => {
    assert.deepEqual(pi.names(), [])
  })
}

{
  const pi = recordingPi()
  const ctx: PiTitleContext = {
    ui: { setTitle: () => {} },
    sessionManager: {
      getSessionId: () => SESSION_ID,
      getSessionName: () => undefined,
      getEntries: () => [user('one')],
    },
    model: {},
    modelRegistry: {
      complete: async () => {
        throw new Error('offline')
      },
    },
  }
  pi.fire('session_start', ctx)
  pi.fire('message_end', ctx, { message: { role: 'user', content: 'one' } })
  await flush()
  check('a failed request leaves the first-message title alone', () => {
    assert.deepEqual(pi.names(), [])
  })
}

{
  const pi = recordingPi()
  let receivedOptions: { maxTokens?: number; temperature?: number } | undefined
  let completeCalled = false
  const ctx: PiTitleContext = {
    ui: { setTitle: () => {} },
    sessionManager: {
      getSessionId: () => SESSION_ID,
      getSessionName: () => undefined,
      getEntries: () => [user('测试一下，你好')],
    },
    model: { provider: 'codemaker', id: 'kimi-k3.2-flash' },
    modelRegistry: {
      streamSimple: (_model, _context, options) => {
        receivedOptions = options
        return {
          result: async () => ({
            content: [
              { type: 'thinking', thinking: 'User greeted in Chinese; pick a short noun phrase.' },
              { type: 'text', text: '会话测试' },
            ],
          }),
        }
      },
      complete: async () => {
        completeCalled = true
        return { content: [{ type: 'text', text: 'wrong path' }] }
      },
    },
  }
  pi.fire('session_start', ctx)
  pi.fire('message_end', ctx, { message: { role: 'user', content: '测试一下，你好' } })
  await flush()
  check('naming prefers streamSimple, omits temperature, budgets thinking tokens, and extracts Chinese text after thinking', () => {
    assert.equal(completeCalled, false)
    assert.equal(receivedOptions?.temperature, undefined)
    assert.ok((receivedOptions?.maxTokens ?? 0) >= 1024, `expected maxTokens >= 1024, got ${receivedOptions?.maxTokens}`)
    assert.deepEqual(pi.names(), ['会话测试'])
  })
}


// ------------------------------------------------------------ replaced sessions
console.log('\n[replacement] a resumed session must not outlive its context')

/**
 * The bug these pin (2026-10-28): the `REPUBLISH_MS` timers kept the context of the
 * session that scheduled them. pi invalidates that context when it replaces the
 * session — `/resume`, `/new`, `/fork`, `/reload` — and reading it from a bare timer
 * callback throws "This extension ctx is stale after session replacement or reload"
 * where nothing catches it: pi exited, so `/resume` in a tab this app started looked
 * like a crash. An uncaught throw here ends the runner too, which is why "the check
 * below ran at all" is half of its assertion.
 */
const sleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms))
const STALE = 'This extension ctx is stale after session replacement or reload.'

/** A session that answers a title until it is marked stale, then throws like pi's. */
function switchable(name: string): {
  manager: PiTitleContext['sessionManager']
  stale: () => void
  reads: () => number
} {
  const state = { stale: false, reads: 0 }
  const live = (): void => {
    if (state.stale) throw new Error(STALE)
    state.reads += 1
  }
  return {
    manager: {
      // Not counted as a read: this stub exists to count TITLE reads, and the id is a
      // different question — the record only needs it once per session start.
      getSessionId: () => SESSION_ID,
      getSessionName: () => (live(), name),
      getEntries: () => (live(), []),
    },
    stale: () => {
      state.stale = true
    },
    reads: () => state.reads,
  }
}

// `/reload` replaces this module without ever showing it a `session_shutdown`, so the
// timers survive in the old copy and meet a context pi has already invalidated.
const reloaded = switchable('old task')
const reloadedPi = recordingPi()
reloadedPi.fire('session_start', { ui: { setTitle: () => {} }, sessionManager: reloaded.manager })
reloaded.stale()

// `/resume` does show a shutdown first — but the timers belong to the session, so the
// new `session_start` is what has to drop them even if that event were missed.
const oldSession = switchable('a task')
const newSession = switchable('b task')
const resumedPi = recordingPi()
resumedPi.fire('session_start', { ui: { setTitle: () => {} }, sessionManager: oldSession.manager })
resumedPi.fire('session_start', { ui: { setTitle: () => {} }, sessionManager: newSession.manager })

await sleep(1400)

check('a stale session never reaches a timer, and a stale throw does not escape', () => {
  // `REPUBLISH_MS[0]` is 1200ms, so by now the first timed pass has fired everywhere.
  assert.equal(reloaded.reads(), 1, 'the stale session was asked for its title again')
  assert.equal(oldSession.reads(), 1, 'the replaced session was published into again')
  assert.equal(newSession.reads(), 2, 'the new session did not re-assert its title')
})

check('the replaced session keeps its own titles and the new one gets both passes', () => {
  assert.deepEqual(reloadedPi.titles(), ['π - old task'])
  assert.deepEqual(resumedPi.titles(), ['π - a task', 'π - b task', 'π - b task'])
})

// -------------------------------------------------------------- the session record
console.log('\n[record] the session this process is in, for the app to read after a reboot')

check('the record folder is the app\'s data dir, and the harness override wins', () => {
  assert.equal(
    recordDir({ APPDATA: 'C:\\Users\\me\\AppData\\Roaming' }),
    join('C:\\Users\\me\\AppData\\Roaming', 'MultiTerminals', 'pi-sessions'),
  )
  // A harness points a whole run somewhere else: a record written to the real folder
  // would be invisible to the app under test.
  assert.equal(
    recordDir({ MT_USER_DATA_DIR: 'D:\\tmp\\run', APPDATA: 'C:\\Users\\me\\AppData\\Roaming' }),
    join('D:\\tmp\\run', 'pi-sessions'),
  )
  // No APPDATA at all is "write nowhere useful", never a crash on the way to starting pi.
  assert.equal(recordDir({}), join('MultiTerminals', 'pi-sessions'))
})

check('a record is one file per pid, naming the session and when it started', () => {
  rememberSession(recordDir(), 4242, SESSION_ID, 1_700_000_000_000)
  assert.deepEqual(JSON.parse(readFileSync(recordFile(4242), 'utf8')), {
    sessionId: SESSION_ID,
    startedAt: 1_700_000_000_000,
  })
})

check('forgetting a record removes it, and forgetting one that is not there is fine', () => {
  forgetSession(recordDir(), 4242)
  assert.equal(existsSync(recordFile(4242)), false)
  forgetSession(recordDir(), 4242)
})

check('the extension records its own process, and drops the record on shutdown', () => {
  const pi = recordingPi()
  pi.fire('session_start', session([]))
  const written = JSON.parse(readFileSync(recordFile(process.pid), 'utf8'))
  assert.equal(written.sessionId, SESSION_ID)
  // The app compares this against the process's own start time, so a record left behind
  // by an earlier process that had this pid is refused. It has to be THIS process's.
  assert.ok(
    Math.abs(written.startedAt - processStartedAt()) < 2000,
    `startedAt ${written.startedAt} is not when this process started`,
  )
  pi.fire('session_shutdown', session([]))
  assert.equal(existsSync(recordFile(process.pid)), false)
})

check('a session manager that cannot name its session leaves a working pi', () => {
  // What a pi older than `getSessionId()` would do, and what an invalidated context does
  // one line later: no record this boot, and no throw escaping into pi.
  const pi = recordingPi()
  pi.fire('session_start', {
    ui: { setTitle: () => {} },
    sessionManager: {
      getSessionId: () => {
        throw new Error('no session id here')
      },
      getSessionName: () => undefined,
      getEntries: () => [],
    },
  })
  assert.equal(existsSync(recordFile(process.pid)), false)
})

rmSync(dataDir, { recursive: true, force: true })

console.log(`\n${passedCount()} checks passed${process.exitCode ? ' (with failures)' : ''}\n`)
