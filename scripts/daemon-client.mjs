// Shared plumbing for talking to the terminal daemon from a script.
//
// The app is not the only client: `daemon-stop.mjs` and `test-daemon.mjs` both
// speak the same newline-delimited JSON protocol over the named pipe, using the
// pipe name and token from <userData>/daemon.json.

import { readFileSync } from 'node:fs'
import { connect } from 'node:net'
import path from 'node:path'
import { StringDecoder } from 'node:string_decoder'

/** Where the daemon's discovery file lives for a given Electron userData dir. */
export function recordPath(userDataDir) {
  return path.join(userDataDir, 'daemon.json')
}

export function readRecord(userDataDir) {
  try {
    const record = JSON.parse(readFileSync(recordPath(userDataDir), 'utf8'))
    if (typeof record?.pipe !== 'string' || typeof record?.token !== 'string') return null
    return record
  } catch {
    return null
  }
}

export function defaultUserDataDir() {
  if (process.platform === 'win32') {
    return path.join(process.env.APPDATA ?? process.env.USERPROFILE ?? '.', 'MultiTerminals')
  }
  if (process.platform === 'darwin') {
    return path.join(process.env.HOME ?? '.', 'Library', 'Application Support', 'MultiTerminals')
  }
  return path.join(
    process.env.XDG_CONFIG_HOME ?? path.join(process.env.HOME ?? '.', '.config'),
    'MultiTerminals',
  )
}

/**
 * Connect to the daemon and authenticate.
 *
 * Resolves to a client with `request(req)` / `close()`. Throws with an
 * actionable message when the daemon is not there (which is the normal state
 * before the app has ever been started).
 *
 * Speaks whatever protocol the daemon's record declares, not a constant of our
 * own: `daemon:stop` has to reach an OLD daemon too — stopping one is exactly
 * what you do during a version transition — and every request these scripts
 * send has existed since version 1. Pass `protocol` to speak something else on
 * purpose (the acceptance test uses it to prove the daemon refuses a mismatched
 * client), and `record` to connect to a daemon whose discovery file has since
 * been overwritten by another.
 *
 * `onMessage` sees every message the handshake and the reply table do not
 * consume — the session stream (`data`, `replay`, `exit`). Flow control is the
 * daemon's business, so a script that wants to behave like a well-behaved
 * client has to ack what it receives, and it cannot do that without this.
 */
export async function connectDaemon(
  userDataDir,
  { client = `script ${process.pid}`, record, protocol, onMessage } = {},
) {
  const found = record ?? readRecord(userDataDir)
  if (!found) throw new Error(`no daemon: ${recordPath(userDataDir)} is missing or unreadable`)
  const speaks = protocol ?? found.protocol

  const sock = await new Promise((resolve, reject) => {
    const s = connect(found.pipe)
    s.setNoDelay(true)
    const timer = setTimeout(() => {
      s.destroy()
      reject(new Error(`timed out connecting to ${found.pipe}`))
    }, 3000)
    s.once('connect', () => {
      clearTimeout(timer)
      resolve(s)
    })
    s.once('error', (err) => {
      clearTimeout(timer)
      s.destroy()
      reject(new Error(`${err.message} (discovery file says pid ${found.pid})`))
    })
  })

  // Not `chunk.toString('utf8')` per chunk: a read boundary can fall inside a
  // multi-byte character, and a session title or cwd with non-ASCII in it is
  // exactly what these replies carry (the listing prints them). Same defect the
  // app and the daemon had — see `LineDecoder` in the protocol crate.
  const decoder = new StringDecoder('utf8')
  let buf = ''
  let rid = 0
  const pending = new Map()
  // Which sessions this connection has already answered, keyed `<id>:<question>`.
  // Answered once, because a terminal replies once and a repeated answer to a
  // forwarded query would be read by the child as keyboard input.
  const asked = new Set()
  let settleReady
  const ready = new Promise((resolve, reject) => {
    settleReady = { resolve, reject }
  })
  const handshakeTimer = setTimeout(() => settleReady.reject(new Error('handshake timed out')), 5000)

  sock.on('data', (chunk) => {
    buf += decoder.write(chunk)
    let nl
    while ((nl = buf.indexOf('\n')) !== -1) {
      const line = buf.slice(0, nl)
      buf = buf.slice(nl + 1)
      if (!line) continue
      let msg
      try {
        msg = JSON.parse(line)
      } catch {
        continue
      }
      if (msg.k === 'ready') {
        clearTimeout(handshakeTimer)
        settleReady.resolve()
      } else if (msg.k === 'denied') {
        clearTimeout(handshakeTimer)
        settleReady.reject(new Error(`daemon refused the connection: ${msg.reason}`))
      } else if (msg.k === 'reply') {
        const entry = pending.get(msg.rid)
        if (!entry) continue
        pending.delete(msg.rid)
        clearTimeout(entry.timer)
        if (msg.ok) entry.resolve(msg.result)
        else entry.reject(new Error(msg.error))
      } else if (msg.k === 'data' || msg.k === 'replay') {
        // Answer the console's opening questions the way a real terminal does: the
        // cursor position (`ESC [ 6 n`) and the primary device attributes (`ESC [ c`).
        //
        // Not a nicety, and not about this client being a terminal in general. The
        // system ConPTY asks "where is the cursor?" the moment a console is created
        // and **paints nothing until it gets an answer**. A bare socket that stays
        // silent therefore gets four characters — the query itself — and then
        // silence, which reads as a broken daemon and is not one. Measured
        // 2026-09-23: the same session produced 4 chars without this and 338 chars
        // (a full prompt) with it.
        //
        // DA1 is the other half of the same story, and it only shows up once the
        // daemon ships its own `conpty.dll`. That ConPTY does NOT answer DA1 — it
        // forwards the child's `ESC [ c` to whoever is attached — and pwsh asks
        // before it prints anything: measured 2026-10-27, the same `-Command`
        // session produced its first byte at 1.5 s with the query unanswered and at
        // 0.9 s answered, against 0.5 s under the system ConPTY that never forwarded
        // it. Unanswered, the wait is the child's own DA1 timeout, and it is long
        // enough to miss a 800 ms sampling window.
        //
        // The Node daemon never needed any of this because node-pty ships its own
        // `conpty.dll`, which does not ask at all — see the "residual" section of
        // docs/tauri-migration-phase1.md. The cursor answer is also what makes ONE
        // script drive both daemons, which is the whole reason the two are
        // interchangeable.
        //
        // The position reported is the bottom-left of a 24-row terminal, which is
        // where a console that has just started puts its cursor. Nothing in these
        // suites depends on the value; what matters is that something answers.
        if (typeof msg.data === 'string') {
          // `k: 'req'` and not a bare request object: `write` is the raw socket
          // writer, and a line the daemon cannot parse as a `ClientMessage` is
          // dropped in silence. Measured — the answer went out looking correct,
          // arrived looking correct, and did nothing, because it was missing the
          // envelope.
          const answers = []
          const ask = (key, reply) => {
            if (asked.has(key)) return
            asked.add(key)
            answers.push(reply)
          }
          if (msg.data.includes('\u001b[6n')) ask(`${msg.id}:cpr`, '\u001b[24;1R')
          if (msg.data.includes('\u001b[c')) ask(`${msg.id}:da1`, '\u001b[?1;2c')
          for (const data of answers) {
            write({ k: 'req', rid: null, req: { m: 'write', id: msg.id, data } })
          }
        }
        if (onMessage) onMessage(msg)
      } else if (onMessage) {
        onMessage(msg)
      }
    }
  })
  sock.on('close', () => settleReady.reject(new Error('the daemon closed the connection')))

  const write = (msg) => sock.write(`${JSON.stringify(msg)}\n`)
  write({
    k: 'hello',
    hello: { token: found.token, protocol: speaks, client },
  })
  await ready

  return {
    record: found,
    request(req, timeoutMs = 10000) {
      const id = ++rid
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          pending.delete(id)
          reject(new Error(`'${req.m}' timed out`))
        }, timeoutMs)
        pending.set(id, { resolve, reject, timer })
        write({ k: 'req', rid: id, req })
      })
    },
    close() {
      sock.end()
      sock.destroy()
    },
  }
}
