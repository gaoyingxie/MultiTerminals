// The grid a client asks for is the grid the pty ends up with — including for a
// session the daemon already held.
//
//   cd src-tauri && cargo build -p multiterminals-daemon
//   node tests/test-daemon-grid.mjs
//
// Why this is its own suite: it is the one part of the open-a-terminal handshake
// the app cannot check for itself. The app FITS a pane before it asks for the
// session, so the `resize` that fit produces goes out while its socket is still
// opening — and `PtyClient.send` drops a message it has nowhere to send. `create`
// is therefore the only message left carrying the grid, and for a session the
// daemon already has, `create` returns early: without applying the grid there,
// nothing ever corrects the pty.
//
// What that looks like from the outside is in the header of the fix's own
// commit, but the short version is a TUI drawing for a window that no longer
// exists — a statusline laid out one width and shown in another, repaired by
// dragging the window edge, because THAT resize has a socket to travel on.
//
// A daemon of its own, in a throwaway directory: the developer's app and its
// live terminals are never touched. Same reason `test-daemon.mjs` runs against
// its own userData — this one just skips the app, which is what makes it fast
// enough to run on every change to the pty handshake.

import { spawn } from 'node:child_process'
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'
// Minimal assertion/polling helpers (the old scripts/cdp.mjs retired with the Tauri shell).
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
function makeChecker() {
  const state = { failures: 0 }
  const check = (label, ok, detail) => {
    console.log(`  ${ok ? 'PASS' : 'FAIL'}  ${label}${detail ? '   ' + detail : ''}`)
    if (!ok) state.failures += 1
  }
  return { check, state }
}
async function waitFor(fn, { timeout = 12000, interval = 200 } = {}) {
  const deadline = Date.now() + timeout
  for (;;) {
    const value = await fn()
    if (value) return value
    if (Date.now() >= deadline) return value
    await sleep(interval)
  }
}
import { connectDaemon, recordPath } from '../scripts/daemon-client.mjs'

const here = path.dirname(fileURLToPath(import.meta.url))
const projectRoot = path.resolve(here, '..')

/**
 * The daemon this run floods.
 *
 *   npm run test:daemon-grid    # `src-tauri/target/debug/multiterminals-daemon.exe`
 *
 * No app and no shell are involved — this suite IS a daemon client, which is why it is the
 * scale test the migration's phase 1 asks for ("8 terminals streaming at once: nothing crashes, nothing drops"). It used to
 * run at the Node daemon as well, and that is how the Rust one was first measured against a
 * flood; since the cutover there is only one daemon, so the `--rust` switch is gone.
 */
const daemonEntry =
  process.env.MT_DAEMON_EXE ??
  path.join(projectRoot, 'src-tauri', 'target', 'debug', 'multiterminals-daemon.exe')

/**
 * Windows PowerShell, by absolute path.
 *
 * Not `pwsh`: this wants a shell that is on every Windows box, resolved here
 * rather than by whatever PATH the daemon happens to inherit.
 */
const SHELL = path.join(
  process.env.SystemRoot ?? 'C:\\Windows',
  'System32',
  'WindowsPowerShell',
  'v1.0',
  'powershell.exe',
)

const STAMP = Date.now().toString(36)
const PIPE = `mt-grid-${STAMP}`
const TOKEN = `MT_TOKEN_${STAMP}`
const SESSION = `s_grid_${STAMP}`

/**
 * The line typed to ask the child what grid it is on.
 *
 * The evaluated answer is `MTGRID_<stamp> 120x40`; the ECHOED command is not,
 * which is what makes the marker safe to count — a match means the shell ran
 * the line, not that the terminal printed it back.
 */
const MARK = `MTGRID_${STAMP}`
const PROBE = `Write-Host "${MARK} $([Console]::WindowWidth)x$([Console]::WindowHeight)"`
const ANSWER = new RegExp(`${MARK} (\\d+)x(\\d+)`, 'g')

const dir = path.join(process.env.TEMP ?? os.tmpdir(), `mt-grid-check-${STAMP}`)
const daemonLog = path.join(dir, 'daemon.log')

const { check, state } = makeChecker()

/** Everything the session has printed, as one string. */
let output = ''
/** When the last byte of it arrived — the shell's own quiet window, see below. */
let lastDataAt = 0
/** Bytes since the counter was last reset, for the repaint checks. */
let bytes = 0

function logTail() {
  try {
    return readFileSync(daemonLog, 'utf8').trimEnd().split('\n').slice(-6).join('\n')
  } catch {
    return '(no daemon log)'
  }
}

/**
 * Wait until the shell has stopped printing.
 *
 * Identical reasoning to the daemon's own startup typing (`SessionManager`):
 * input that lands before PSReadLine is in its read loop is silently dropped,
 * so "the prompt is drawn" has to be inferred from output going quiet rather
 * than from a fixed sleep.
 */
async function settle(quietMs = 700, timeout = 20000) {
  const deadline = Date.now() + timeout
  for (;;) {
    const at = lastDataAt
    await sleep(quietMs)
    if (lastDataAt === at) return true
    if (Date.now() >= deadline) return false
  }
}

/** Type the probe and read back the grid the CHILD answers with. */
async function askGrid(client, id) {
  const seen = () => [...output.matchAll(ANSWER)].length
  const before = seen()
  await client.request({ m: 'write', id, data: `${PROBE}\r` })
  const answered = await waitFor(() => seen() > before, { timeout: 15000 })
  if (!answered) return null
  const hit = [...output.matchAll(ANSWER)].pop()
  return { cols: Number(hit[1]), rows: Number(hit[2]) }
}

const grid = (g) => (g === null ? 'no answer' : `${g.cols}x${g.rows}`)

async function main() {
  if (!existsSync(daemonEntry)) {
    console.error(
      `no daemon at ${daemonEntry} — run: cd src-tauri && cargo build -p multiterminals-daemon`,
    )
    process.exit(1)
  }

  let child = null
  let client = null
  try {
    // Its own program: three arguments and no interpreter in front of it.
    child = spawn(daemonEntry, ['--dir', dir, '--pipe', PIPE, '--token', TOKEN], {
      detached: true,
      stdio: 'ignore',
      windowsHide: true,
      env: { ...process.env },
    })
    child.unref()

    const up = await waitFor(() => existsSync(recordPath(dir)) && recordPath(dir), {
      timeout: 20000,
    })
    if (!up) throw new Error(`the daemon never wrote ${recordPath(dir)}\n${logTail()}`)

    client = await connectDaemon(dir, {
      client: `grid-suite ${process.pid}`,
      onMessage: (msg) => {
        if (msg.k !== 'data' && msg.k !== 'replay') return
        output += msg.data
        bytes += msg.data.length
        lastDataAt = Date.now()
        // A well-behaved client acks: the daemon pauses a session whose client
        // stops consuming, and this one reads the stream only to parse it.
        void client.request({ m: 'ack', id: msg.id, chars: msg.data.length }).catch(() => {})
      },
    })

    const create = (cols, rows) =>
      client.request({
        m: 'create',
        id: SESSION,
        cwd: projectRoot,
        title: 'grid probe',
        shell: SHELL,
        cols,
        rows,
      })

    // ---- 1. a session that does not exist yet is spawned at the asked grid ----
    const first = await create(100, 30)
    await client.request({ m: 'attach', id: SESSION, since: 0 })
    await settle()
    const spawned = await askGrid(client, SESSION)
    check(
      'a new session is spawned at the grid its create asked for',
      spawned !== null && spawned.cols === 100 && spawned.rows === 30,
      `asked 100x30, child says ${grid(spawned)}`,
    )

    // ---- 2. the same ask, for a session the daemon already has ----
    //
    // This is the app relaunching onto a terminal that is still running: same
    // id, same shell, a pane that is NOT the size the pty was left at.
    const again = await create(120, 40)
    check(
      'the second create reused the live session instead of respawning it',
      again.pid === first.pid,
      `pid ${first.pid} then ${again.pid}`,
    )
    await settle()
    const applied = await askGrid(client, SESSION)
    check(
      'a create for a LIVE session moves the pty to the grid it carries',
      applied !== null && applied.cols === 120 && applied.rows === 40,
      `asked 120x40, child says ${grid(applied)}`,
    )

    // ---- 3. the resize path still works ----
    //
    // The app's other half: a pane that changes size while the socket is up.
    // Here mostly so the shared clamp cannot regress unnoticed.
    await client.request({ m: 'resize', id: SESSION, cols: 90, rows: 25 })
    await settle()
    const resized = await askGrid(client, SESSION)
    check(
      'a resize moves the pty to the grid it carries',
      resized !== null && resized.cols === 90 && resized.rows === 25,
      `asked 90x25, child says ${grid(resized)}`,
    )

    // ---- 4. attaching makes the child repaint ----
    //
    // The half of a reattach that no grid can fix. A client that has just
    // attached holds a terminal built from a REPLAY — the tail of a byte
    // stream, which is not the screen that stream drew. A program that
    // positions itself with relative moves (Ink, and so Claude Code's input box
    // and statusline) puts its next frame wherever the replay left the cursor,
    // and the rows it does not own keep whatever the replay happened to put
    // there — so the frame comes out with lines missing. The cure is the one
    // the user already found for themselves ("drag the window edge and it comes
    // back"), which is why the daemon now does it for them on the way in.
    bytes = 0
    await client.request({ m: 'attach', id: SESSION, since: 1 << 30 })
    const repainted = await waitFor(() => bytes > 0, { timeout: 4000 })
    check(
      'attaching makes the child repaint its screen',
      repainted === true,
      `${bytes} bytes after the attach`,
    )

    // Why the nudge MOVES the size instead of re-sending it. Measured on this
    // machine: ConPTY says nothing at all for a resize to the size the console
    // already has, so a same-size "repaint" would be silence. Pinned as a check
    // because it is the whole reason for the nudge's extra step; if a future
    // ConPTY starts repainting here, that step becomes redundant rather than
    // wrong, and this is the check that will say so.
    await settle()
    bytes = 0
    await client.request({ m: 'resize', id: SESSION, cols: 90, rows: 25 })
    await sleep(1200)
    check(
      'and a size the console already has is silence (which is why the nudge moves it)',
      bytes === 0,
      `${bytes} bytes`,
    )

    await client.request({
      m: 'write', id: SESSION,
      data: "1..1000 | ForEach-Object { Write-Host ('frame ' + $_); Start-Sleep -Milliseconds 2 }\r",
    })
    for (let attempt = 0; attempt < 12; attempt++) {
      let observer = null
      const frames = []
      try {
        observer = await connectDaemon(dir, {
          client: `replay-order-${attempt}`,
          onMessage: (message) => {
            if (message.id !== SESSION || !['data', 'replay'].includes(message.k)) return
            frames.push(message.k)
            void observer?.request({ m: 'ack', id: SESSION, chars: message.data.length }).catch(() => {})
          },
        })
        await observer.request({ m: 'attach', id: SESSION, since: 0 })
        check(`attach ${attempt + 1} queues replay before live output`,
          frames[0] === 'replay' && frames.filter((kind) => kind === 'replay').length === 1,
          JSON.stringify(frames))
      } finally {
        observer?.close()
      }
    }
    const simultaneousId = `${SESSION}_concurrent`
    const peers = await Promise.all(Array.from({ length: 8 }, (_, index) =>
      connectDaemon(dir, { client: `concurrent-create-${index}` })))
    try {
      const creations = await Promise.all(peers.map((peer) => peer.request({
        m: 'create', id: simultaneousId, cwd: projectRoot, title: 'concurrent',
        shell: SHELL, cols: 80, rows: 24,
      })))
      check('eight simultaneous creates of one id return the same process',
        new Set(creations.map((creation) => creation.pid)).size === 1,
        JSON.stringify(creations))
      const sessions = await client.request({ m: 'list' })
      check('one concurrent session is registered',
        sessions.filter((session) => session.id === simultaneousId).length === 1)
    } finally {
      await client.request({ m: 'kill', id: simultaneousId })
      for (const peer of peers) peer.close()
    }
  } finally {
    // Order matters: the shells are children of the daemon, so stopping the
    // daemon first would leave one behind on every run.
    try {
      await client?.request({ m: 'kill', id: SESSION })
    } catch {
      /* never created, or already gone */
    }
    try {
      await client?.request({ m: 'shutdown' })
    } catch {
      /* it may exit before it answers */
    }
    client?.close()
    if (child) {
      await waitFor(() => child.exitCode !== null || child.signalCode !== null, { timeout: 5000 })
      if (child.exitCode === null && child.signalCode === null) child.kill()
    }
    rmSync(dir, { recursive: true, force: true })
  }
}

await main().catch((err) => {
  console.error(`  FAIL  the suite could not run: ${err.message}`)
  state.failures += 1
})

console.log(
  `\n=== test-daemon-grid: ${state.failures === 0 ? 'ALL PASS' : `${state.failures} FAILURE(S)`} ===`,
)
process.exit(state.failures === 0 ? 0 : 1)
