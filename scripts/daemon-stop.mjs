// Stop the terminal daemon — and everything running inside it.
//
//   npm run daemon:stop                 # list terminals, then kill them all
//   npm run daemon:stop -- --list       # only show what is running
//   npm run daemon:stop -- --force      # skip the listing and the 5s abort window
//   node scripts/daemon-stop.mjs --user-data-dir <dir>
//
// Closing the app window does NOT stop terminals any more: the ptys belong to a
// daemon that outlives the app on purpose, so a `claude` in the middle of a task
// is still there when you reopen it. That makes "kill everything" an explicit
// action, and this is it.
//
// Note: if the app is running, it will start a fresh daemon the next time you
// open a terminal. This stops what is running NOW.

import { connectDaemon, defaultUserDataDir, readRecord, recordPath } from './daemon-client.mjs'

const args = process.argv.slice(2)
const flag = (name) => args.includes(name)
/** Accepts both `--flag value` and `--flag=value`, since shells differ. */
const value = (name) => {
  const joined = args.find((a) => a.startsWith(`${name}=`))
  if (joined) return joined.slice(name.length + 1)
  const at = args.indexOf(name)
  return at === -1 ? null : (args[at + 1] ?? null)
}

const dir = value('--user-data-dir') ?? defaultUserDataDir()

let daemon
try {
  daemon = await connectDaemon(dir, { client: `daemon-stop ${process.pid}` })
} catch (err) {
  // Not every failure here means "nothing is running", and reporting them all
  // as that hides real breakage behind a success exit code. The one answer
  // that really is "nothing to stop" is a missing discovery file; anything
  // else needs the record's pid to tell a stale file from a live daemon that
  // is refusing to talk.
  const found = readRecord(dir)
  if (!found) {
    console.log(`no daemon to stop (${recordPath(dir)}): ${err.message}`)
    process.exit(0)
  }
  // ESRCH means the pid is gone; EPERM on Windows means it exists but belongs
  // to another user, which is a daemon this script cannot speak to either way.
  let pidAlive = false
  try {
    process.kill(found.pid, 0)
    pidAlive = true
  } catch (e) {
    if (e?.code !== 'ESRCH') pidAlive = true
  }
  if (!pidAlive) {
    console.log(`stale discovery file: daemon pid ${found.pid} is gone, so nothing is running (${recordPath(dir)})`)
    process.exit(0)
  }
  console.error(`cannot stop the daemon (pid ${found.pid} is alive): ${err.message}`)
  process.exit(1)
}

const sessions = await daemon.request({ m: 'list' })

if (sessions.length === 0) {
  console.log(`daemon pid ${daemon.record.pid} is running; no terminals are open`)
} else {
  console.log(`daemon pid ${daemon.record.pid} — ${sessions.length} terminal(s):`)
  for (const s of sessions) {
    const age = Math.round((Date.now() - Date.parse(s.startedAt)) / 1000)
    console.log(
      `  ${s.id}  pid ${String(s.pid).padEnd(7)} ${s.alive ? 'running' : 'exited '} ` +
        `${String(age).padStart(6)}s  ${s.title}  (${s.cwd})`,
    )
  }
}

if (flag('--list')) {
  daemon.close()
  process.exit(0)
}

if (sessions.length > 0 && !flag('--force')) {
  console.log('\nkilling every terminal above and stopping the daemon (Ctrl+C within 5s to abort)')
  await new Promise((r) => setTimeout(r, 5000))
}

try {
  await daemon.request({ m: 'shutdown' })
  console.log('daemon stopped')
} catch (err) {
  console.error(`shutdown failed: ${err.message}`)
  process.exit(1)
}
daemon.close()
process.exit(0)
