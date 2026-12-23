/**
 * Unit checks for `extensions/pi-subagents.ts`, the extension that republishes
 * pi's background subagents into the RPC stream.
 *
 * The roster is the only thing this extension owns; the status frame around it
 * is chat-rpc's half. What matters here is the boundary: background spawns are
 * rows, blocking calls are not (their card is already in the transcript), a
 * resumed agent keeps its original clock, and anything malformed can only make
 * the strip smaller — never throw into pi's run.
 *
 * Run: node --experimental-strip-types tests/test-pi-status.ts
 */

import { BackgroundRoster } from '../extensions/pi-subagents.ts'
import { check, passedCount } from './check.ts'

function expect(label: string, ok: boolean, detail = ''): void {
  check(label, () => {
    if (!ok) throw new Error(detail === '' ? label : `${label}: ${detail}`)
  })
}

const startedAt = 1_760_000_000_000

{
  const roster = new BackgroundRoster()
  expect(
    'a background spawn becomes a row',
    roster.created({ id: 'a1', type: 'scout', description: 'audit the daemon', isBackground: true }, startedAt) && roster.list().length === 1
  )
}

{
  const roster = new BackgroundRoster()
  roster.created({ id: 'a1', type: 'scout', description: 'audit the daemon', isBackground: true }, startedAt)
  const [row] = roster.list()
  expect(
    'the row keeps the spawn label and clock',
    row.id === 'a1' && row.type === 'scout' && row.description === 'audit the daemon' && row.startedAt === startedAt,
    JSON.stringify(row)
  )
}

{
  const roster = new BackgroundRoster()
  expect('a foreground spawn is not a row', !roster.created({ id: 'a1', type: 'scout', description: 'x', isBackground: false }, startedAt))
  expect('a blocking start is not a row', !roster.started({ id: 'a1', type: 'scout', description: 'x' }))
  expect('the roster stays empty', roster.list().length === 0)
}

{
  const roster = new BackgroundRoster()
  roster.created({ id: 'a1', type: 'scout', description: 'audit the daemon', isBackground: true }, startedAt)
  const changed = roster.started({ id: 'a1', type: 'scout', description: 'audit the daemon (in progress)' })
  expect('a tracked agent may refine its label', changed && roster.list()[0].description === 'audit the daemon (in progress)', JSON.stringify(roster.list()))
  expect('an unchanged start repaints nothing', !roster.started({ id: 'a1', type: 'scout', description: 'audit the daemon (in progress)' }))
}

{
  const roster = new BackgroundRoster()
  roster.created({ id: 'a1', type: 'scout', description: 'audit the daemon', isBackground: true }, startedAt)
  const resumed = roster.created({ id: 'a1', type: 'scout', description: 'audit the daemon', isBackground: true }, startedAt + 60_000)
  expect('a re-announced agent keeps its clock', !resumed && roster.list()[0].startedAt === startedAt, JSON.stringify(roster.list()))
}

{
  const roster = new BackgroundRoster()
  roster.created({ id: 'a1', type: 'scout', description: 'audit the daemon', isBackground: true }, startedAt)
  roster.created({ id: 'a2', type: 'worker', description: 'tidy the IPC', isBackground: true }, startedAt)
  expect('completed ends one row', roster.ended({ id: 'a1', type: 'scout', description: 'audit the daemon' }) && roster.list().length === 1, JSON.stringify(roster.list()))
  expect('failed ends one row', roster.ended({ id: 'a2' }) && roster.list().length === 0)
  expect('ending an unknown id is nothing', !roster.ended({ id: 'a9' }))
}

{
  const roster = new BackgroundRoster()
  roster.created({ id: 'a1', type: 'scout', description: 'audit the daemon', isBackground: true }, startedAt)
  roster.created({ id: 'a2', type: 'worker', description: 'tidy the IPC', isBackground: true }, startedAt + 1)
  const text = roster.text()
  const parsed = JSON.parse(text) as { subagents: unknown[] }
  expect('the status text carries every row', parsed.subagents.length === 2, text)
  expect('clearing reports a change', roster.clear() && roster.list().length === 0)
  expect('an empty roster has an empty text', roster.text() === '')
  expect('clearing an empty roster is silent', !roster.clear())
}

{
  const roster = new BackgroundRoster()
  expect('garbage events are ignored', !roster.created(null) && !roster.created('x') && !roster.started(42) && !roster.ended([]))
  expect('an idless event is ignored', !roster.created({ type: 'scout', description: 'x', isBackground: true }))
}

console.log(`\n=== test-pi-status: ${passedCount()} passed ===`)
