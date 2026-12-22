// Dev helper: seed a workspace.json so the app has something to show.
//
//   node scripts/seed-dev-state.mjs                 # this checkout, two terminals
//   node scripts/seed-dev-state.mjs ~/code/a ~/code/b
//   node scripts/seed-dev-state.mjs --force         # overwrite whatever is there
//   node scripts/seed-dev-state.mjs --dir /tmp/ud   # somewhere other than the real one
//
// Two rules this script learned the hard way:
//
//  1. It does NOT overwrite an existing workspace.json without --force. It used
//     to, unconditionally, and the file it replaces is the user's real workspace —
//     every project, every tab arrangement. Seeding a fixture is not a reason to
//     lose that, and the failure is silent and complete.
//  2. It does not hardcode anyone's folders. It used to list five projects under
//     hardcoded folders and one under another user's home directory: on any other
//     machine that is five broken rows and one stranger's path. The default is
//     this checkout, which is derived from the script's own location; anything
//     else comes from the command line.

import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

/** This checkout, from the script's own location rather than hardcoded. */
const repoRoot = path.dirname(path.dirname(fileURLToPath(import.meta.url)))

const argv = process.argv.slice(2)
const force = argv.includes('--force')
const dirFlag = argv.indexOf('--dir')
const customDir = dirFlag >= 0 ? argv[dirFlag + 1] : null
const folders = argv.filter((a, i) => !a.startsWith('--') && i !== dirFlag + 1)

const dir = customDir
  ? path.resolve(customDir)
  : path.join(process.env.APPDATA ?? process.env.HOME ?? '.', 'MultiTerminals')
const file = path.join(dir, 'workspace.json')

if (dirFlag >= 0 && customDir === undefined) {
  console.error('--dir needs a path:  --dir /tmp/ud')
  process.exit(2)
}

// -------------------------------------------------------------------- guard ---
if (existsSync(file) && !force) {
  let summary = 'unreadable'
  try {
    const current = JSON.parse(readFileSync(file, 'utf8'))
    const n = Array.isArray(current.projects) ? current.projects.length : 0
    const t = Array.isArray(current.sessions) ? current.sessions.length : 0
    summary = `${n} project(s), ${t} terminal(s)`
  } catch {
    /* not JSON — say so and still refuse, which is the point */
  }
  console.error(
    `\nRefusing to overwrite ${file}\n` +
      `  it already holds ${summary}.\n\n` +
      'Seeding is for a workspace with nothing in it. If you really mean to replace it:\n' +
      `    node scripts/seed-dev-state.mjs --force${folders.length > 0 ? ' ' + folders.join(' ') : ''}\n\n` +
      'To seed somewhere else instead (and leave yours alone):\n' +
      `    node scripts/seed-dev-state.mjs --dir ${path.join(process.env.TEMP ?? '/tmp', 'mt-seed')}\n`,
  )
  process.exit(1)
}

// ------------------------------------------------------------------- write ---
const paths = folders.length > 0 ? folders.map((f) => path.resolve(f)) : [repoRoot]
// Two groups so the seeded workspace shows the level the app gained on
// 2026-09-18; both are seeded into the first one, so the second is an empty band
// and a visible drop target for the drag.
const workspaces = [
  { id: 'w_default', name: 'default', collapsed: false },
  { id: 'w_scratch', name: 'scratch', collapsed: false },
]
const projects = paths.map((p, i) => ({
  id: `p_${i + 1}`,
  name: path.basename(p),
  path: p,
  collapsed: false,
  workspaceId: workspaces[0].id,
}))
// Two terminals in the first project: one is a sidebar with a single row, and the
// point of seeding anything is to see the shape the UI takes with more than one.
const sessions = projects.slice(0, 1).flatMap((p) => [
  { id: 's_1', projectId: p.id, cwd: p.path, title: p.name },
  { id: 's_2', projectId: p.id, cwd: p.path, title: `${p.name} 2` },
])

mkdirSync(dir, { recursive: true })
writeFileSync(
  file,
  JSON.stringify(
    {
      version: 1,
      workspaces,
      projects,
      sessions,
      activeProjectId: projects[0].id,
      activeSessionId: sessions[0]?.id ?? null,
      settings: { shell: null, fontSize: 14.5, scrollback: 10000, sidebarWidth: 258 },
      window: { x: 80, y: 60, width: 1300, height: 840, maximized: false },
    },
    null,
    2,
  ),
)

console.log('seeded ->', file)
console.log('  workspaces:', workspaces.map((w) => w.name).join(', '))
for (const p of projects) console.log('  ', p.name.padEnd(20), p.path, existsSync(p.path) ? '' : '(does not exist)')
