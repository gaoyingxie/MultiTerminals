// The comment store behind the Review panel: numbering, status filters, and the batch wrap-up
// actions that close a round (resolve every sent comment, then clear the resolved ones).
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createCommentStore, STATUS } from '../src/review-store.js'

function comment(store, text, slideIndex = 0) {
  return store.add({
    slideIndex,
    mode: 'element',
    node: { id: String(store.comments.length + 1), name: 'Title', type: 'shape', textPreview: text },
    elements: [],
    rectNorm: { x: 0.1, y: 0.1, w: 0.3, h: 0.1 },
    text
  })
}

test('a new comment is pending and numbered from one', () => {
  const store = createCommentStore()
  const first = comment(store, 'a')
  const second = comment(store, 'b')
  assert.equal(first.status, STATUS.pending)
  assert.equal(first.sentAt, null)
  assert.deepEqual([store.numberOf(first.id), store.numberOf(second.id)].sort(), [1, 2])
  assert.deepEqual(store.numbered().map((entry) => entry.number), [1, 2])
})

test('markSent only touches sent comments, so a resolved one is never sent twice', () => {
  const reasons = []
  const store = createCommentStore((reason) => reasons.push(reason))
  const first = comment(store, 'a')
  const second = comment(store, 'b')
  store.setResolved(second.id, true)
  reasons.length = 0

  store.markSent([first.id, second.id])
  const sent = store.comments.find((entry) => entry.id === first.id)
  assert.equal(sent.status, STATUS.sent)
  assert.ok(Number.isFinite(sent.sentAt))
  assert.equal(store.comments.find((entry) => entry.id === second.id).status, STATUS.resolved)
  assert.deepEqual(store.filter({ status: STATUS.sent }).map((entry) => entry.id), [first.id])
  assert.deepEqual(reasons, ['status'])
})

test('resolveAllSent closes the sent round but leaves pending and resolved comments alone', () => {
  const reasons = []
  const store = createCommentStore((reason) => reasons.push(reason))
  const sent = comment(store, 'sent')
  const pending = comment(store, 'pending')
  const resolved = comment(store, 'resolved')
  store.markSent([sent.id])
  store.setResolved(resolved.id, true)
  reasons.length = 0

  assert.equal(store.resolveAllSent(), 1)
  assert.equal(store.comments.find((entry) => entry.id === sent.id).status, STATUS.resolved)
  assert.equal(store.comments.find((entry) => entry.id === pending.id).status, STATUS.pending)
  assert.equal(store.comments.find((entry) => entry.id === resolved.id).status, STATUS.resolved)
  assert.deepEqual(reasons, ['status'])

  // Nothing left to resolve: no second change event.
  assert.equal(store.resolveAllSent(), 0)
  assert.deepEqual(reasons, ['status'])
})

test('clearResolved drops resolved comments and renumbers the rest from one', () => {
  const reasons = []
  const store = createCommentStore((reason) => reasons.push(reason))
  const first = comment(store, 'a')
  const second = comment(store, 'b')
  const third = comment(store, 'c')
  store.markSent([first.id, second.id])
  store.setResolved(first.id, true)
  store.setResolved(second.id, true)
  reasons.length = 0

  assert.equal(store.clearResolved(), 2)
  assert.deepEqual(store.comments.map((entry) => entry.id), [third.id])
  assert.equal(store.numberOf(third.id), 1)
  assert.deepEqual(reasons, ['delete'])

  assert.equal(store.clearResolved(), 0)
  assert.deepEqual(reasons, ['delete'])
})

test('status filters split pending, sent and resolved comments', () => {
  const store = createCommentStore()
  const first = comment(store, 'a')
  const second = comment(store, 'b')
  const third = comment(store, 'c')
  store.markSent([second.id])
  store.setResolved(third.id, true)

  assert.deepEqual(store.filter({ status: STATUS.pending }).map((entry) => entry.id), [first.id])
  assert.deepEqual(store.filter({ status: STATUS.sent }).map((entry) => entry.id), [second.id])
  assert.deepEqual(store.filter({ status: STATUS.resolved }).map((entry) => entry.id), [third.id])
  assert.equal(store.filter({ status: 'any' }).length, 3)
})

test('reopening a sent comment keeps it sent instead of sending it again', () => {
  const store = createCommentStore()
  const first = comment(store, 'a')
  store.markSent([first.id])
  store.setResolved(first.id, false)
  assert.equal(store.comments[0].status, STATUS.sent)
})

test('setFile loads stored comments, keeps local ones and normalizes bad entries', () => {
  const reasons = []
  const store = createCommentStore((reason) => reasons.push(reason))
  const local = comment(store, 'typed during startup')
  reasons.length = 0

  store.setFile('ws::deck.pptx', [
    {
      id: 'stored-1',
      slideIndex: 2,
      mode: 'area',
      elements: [{ id: '7', name: 'Table 1', type: 'table', textPreview: 'Region' }],
      rectNorm: { x: 0.2, y: 0.3, w: 0.4, h: 0.2 },
      text: 'stored',
      status: 'sent',
      createdAt: 1,
      sentAt: 2
    },
    { slideIndex: -1, mode: 'element', rectNorm: { x: 0, y: 0, w: 1, h: 1 }, text: 'bad' },
    'not a comment'
  ])

  assert.equal(store.loaded, true)
  assert.equal(store.fileKey, 'ws::deck.pptx')
  assert.deepEqual(store.comments.map((entry) => entry.id), ['stored-1', local.id])
  assert.equal(store.comments[0].status, STATUS.sent)
  assert.equal(store.comments[0].number, undefined)
  assert.deepEqual(reasons, ['load'])
})

// ---------------------------------------------------------------------------
// F3 persistence: synchronous localStorage drafts, merge-by-id, pre-load dirty edits.

import { commentsEquivalent, draftStorageKey, mergeComments, readDraft } from '../src/comment-merge.js'

function fakeStorage({ throwOnWrite = false, throwOnRead = false } = {}) {
  const map = new Map()
  return {
    map,
    getItem(key) {
      if (throwOnRead) throw new Error('SecurityError: storage disabled')
      return map.has(key) ? map.get(key) : null
    },
    setItem(key, value) {
      if (throwOnWrite) throw new Error('QuotaExceededError')
      map.set(key, String(value))
    },
    removeItem(key) {
      map.delete(key)
    }
  }
}

function fields(text, mode = 'element') {
  return {
    slideIndex: 0,
    mode,
    node: mode === 'element' ? { id: '4', name: 'Title 1', type: 'shape', textPreview: text } : null,
    elements: mode === 'area' ? [{ id: '5', name: 'Box', type: 'shape', textPreview: '' }] : [],
    rectNorm: { x: 0.1, y: 0.2, w: 0.3, h: 0.1 },
    text
  }
}

test('mergeComments unions by id, prefers newer updatedAt, honors deletedIds and is stable', () => {
  const l1 = { id: 'l1', text: 'ledger only', createdAt: 10, updatedAt: 10 }
  const sharedOld = { id: 's1', text: 'old ledger text', createdAt: 10, updatedAt: 10 }
  const sharedNewInDraft = { id: 's2', text: 'draft newer text', createdAt: 10, updatedAt: 50 }
  const draftOnly = { id: 'd1', text: 'from draft', createdAt: 20, updatedAt: 20 }
  const sharedOlderDraft = { id: 's3', text: 'ledger newer wins', createdAt: 10, updatedAt: 100 }
  const deletedInDraft = { id: 'del1', text: 'deleted before kill', createdAt: 5, updatedAt: 5 }

  const merged = mergeComments(
    [l1, sharedOld, { id: 's2', text: 'stale ledger', createdAt: 10, updatedAt: 20 }, sharedOlderDraft, deletedInDraft],
    {
      updatedAt: 60,
      deletedIds: ['del1'],
      comments: [
        { ...sharedOld, text: 'stale draft', updatedAt: 5 },
        sharedNewInDraft,
        draftOnly,
        { id: 's3', text: 'older draft loses', createdAt: 10, updatedAt: 30 }
      ]
    }
  )

  const byId = new Map(merged.map((c) => [c.id, c]))
  assert.equal(byId.get('l1').text, 'ledger only')
  assert.equal(byId.get('s1').text, 'old ledger text')
  assert.equal(byId.get('s2').text, 'draft newer text')
  assert.equal(byId.get('s3').text, 'ledger newer wins')
  assert.equal(byId.get('d1').text, 'from draft')
  assert.equal(byId.has('del1'), false)

  // Exact ties keep ledger entries, and merging an already-clean draft is a fixed point.
  const cleanDraft = { comments: merged, deletedIds: [] }
  assert.equal(commentsEquivalent(mergeComments(merged, cleanDraft), merged), true)
  assert.equal(commentsEquivalent(mergeComments(merged, null), merged), true)
})

test('comments written right before a process kill are recovered from localStorage on next open', () => {
  const storage = fakeStorage()
  let clock = 1000
  const now = () => ++clock

  // Session 1: file loaded and clean, then a comment is added 1 ms before kill (no debounce elapsed).
  const s1 = createCommentStore(() => {}, { storage, now })
  s1.setFile('ws::a.pptx', [
    { id: 'c1', slideIndex: 0, mode: 'element', rectNorm: { x: 0, y: 0, w: 0.2, h: 0.1 }, text: 'old', createdAt: 10, updatedAt: 10 }
  ])
  s1.markSaved()
  assert.equal(s1.dirty, false)

  const late = s1.add(fields('written at t-1ms before kill'))
  // Synchronously in localStorage WITHOUT waiting for any debounce timer:
  const rawDraft = JSON.parse(storage.getItem(draftStorageKey('ws::a.pptx')))
  assert.equal(rawDraft.dirty, true)
  assert.ok(rawDraft.comments.some((c) => c.id === late.id))

  // Simulate WebView2 process death: brand-new store instance sharing only localStorage.
  const onLoad = []
  const s2 = createCommentStore((reason) => onLoad.push({ reason, dirty: s2.dirty }), { storage, now })
  s2.setFile('ws::a.pptx', [
    { id: 'c1', slideIndex: 0, mode: 'element', rectNorm: { x: 0, y: 0, w: 0.2, h: 0.1 }, text: 'old', createdAt: 10, updatedAt: 10 }
  ])

  assert.deepEqual(s2.comments.map((c) => c.text).sort(), ['old', 'written at t-1ms before kill'].sort())
  assert.equal(s2.dirty, true, 'merged draft is dirty so it is written back to the ledger')
  assert.deepEqual(onLoad, [{ reason: 'load', dirty: true }], 'load event reports dirty so editor saves immediately')

  // Once ledger save is confirmed and the next open loads that saved ledger, no further save is triggered.
  const savedLedger = s2.comments.map((c) => ({ ...c }))
  assert.equal(s2.markSaved(s2.revision), true)
  assert.equal(s2.dirty, false)
  const s3 = createCommentStore(() => {}, { storage, now })
  s3.setFile('ws::a.pptx', savedLedger)
  assert.equal(s3.dirty, false, 'after ledger save round-trip, clean draft causes no redundant save loop')
})

test('deletions made before a kill do not resurrect from a stale ledger', () => {
  const storage = fakeStorage()
  let clock = 500
  const now = () => ++clock
  const ledger = [
    { id: 'keep', slideIndex: 0, mode: 'element', rectNorm: { x: 0, y: 0, w: 0.2, h: 0.1 }, text: 'keep me', createdAt: 1, updatedAt: 1 },
    { id: 'gone', slideIndex: 0, mode: 'element', rectNorm: { x: 0, y: 0, w: 0.2, h: 0.1 }, text: 'delete me', createdAt: 2, updatedAt: 2 }
  ]
  const s1 = createCommentStore(() => {}, { storage, now })
  s1.setFile('k1', ledger)
  s1.markSaved()
  s1.remove('gone')
  // Process dies before saveComments IPC runs.

  const s2 = createCommentStore(() => {}, { storage, now })
  s2.setFile('k1', ledger)
  assert.deepEqual(s2.comments.map((c) => c.id), ['keep'])
  assert.equal(s2.dirty, true)
})

test('area comments added before identifyFile/loadComments completes are marked dirty and saved after setFile', () => {
  const storage = fakeStorage()
  const events = []
  let clock = 900
  const store = createCommentStore((reason) => events.push({ reason, dirty: store.dirty, loaded: store.loaded }), {
    storage,
    now: () => ++clock
  })

  // User draws an area comment before loadComments returned.
  const early = store.add(fields('area drawn during load', 'area'))
  assert.equal(store.loaded, false)
  assert.equal(store.fileKey, null)
  assert.equal(store.dirty, true)
  assert.equal(store.dirtyWhileUnloaded, true)

  // Simulate overlapping ledger response arriving after the user already typed two comments.
  store.add(fields('second comment before load', 'area'))
  store.setFile('abs:c:/deck.pptx', [
    { id: 'ledger-1', slideIndex: 1, mode: 'area', rectNorm: { x: 0, y: 0, w: 0.5, h: 0.5 }, text: 'stored area', createdAt: 5, updatedAt: 5 }
  ], { updatedAt: 77 })

  assert.equal(store.loaded, true)
  assert.equal(store.fileKey, 'abs:c:/deck.pptx')
  assert.equal(store.dirty, true, 'local pre-load comments differ from ledger -> must trigger save')
  assert.equal(store.comments.length, 3)
  assert.ok(store.comments.some((c) => c.id === early.id && c.text === 'area drawn during load'))
  assert.ok(store.comments.some((c) => c.text === 'second comment before load'))
  assert.ok(store.comments.some((c) => c.id === 'ledger-1'))
  const lastLoad = events.filter((e) => e.reason === 'load').at(-1)
  assert.equal(lastLoad.dirty, true)
})

test('local edits to an existing comment id before setFile are not overwritten by an older ledger copy', () => {
  const store = createCommentStore(() => {}, { storage: fakeStorage(), now: (() => { let t = 100; return () => ++t })() })
  store.setFile('ka', [{ id: 'x', slideIndex: 0, mode: 'element', rectNorm: { x: 0, y: 0, w: 0.1, h: 0.1 }, text: 'before', createdAt: 10, updatedAt: 10 }])
  store.markSaved()
  store.update('x', { text: 'edited right after switch' })
  // Re-simulate an in-flight loadComments response with the pre-edit ledger copy.
  store.setFile('ka', [{ id: 'x', slideIndex: 0, mode: 'element', rectNorm: { x: 0, y: 0, w: 0.1, h: 0.1 }, text: 'before', createdAt: 10, updatedAt: 10 }])
  assert.equal(store.comments.find((c) => c.id === 'x').text, 'edited right after switch')
  assert.equal(store.dirty, true)
})

test('localStorage quota or access errors never crash store operations', () => {
  const broken = fakeStorage({ throwOnWrite: true, throwOnRead: true })
  const store = createCommentStore(() => {}, { storage: broken })
  store.setFile('k', [])
  assert.doesNotThrow(() => {
    const c = store.add(fields('still works'))
    store.update(c.id, { text: 'updated' })
    store.markSent([c.id])
    store.persistDraftNow()
    store.markSaved()
    store.remove(c.id)
  })
  assert.equal(store.comments.length, 0)
})

test('switching keys on the same store flushes old draft under old key and never leaks old comments into new file', () => {
  const storage = fakeStorage()
  let clock = 1
  const store = createCommentStore(() => {}, { storage, now: () => ++clock })
  store.setFile('keyA', [])
  const aComment = store.add(fields('belongs to A only'))

  store.setFile('keyB', [{ id: 'b1', slideIndex: 0, mode: 'element', rectNorm: { x: 0, y: 0, w: 0.1, h: 0.1 }, text: 'belongs to B', createdAt: 2, updatedAt: 2 }])

  assert.deepEqual(store.comments.map((c) => c.id), ['b1'])
  assert.ok(!store.comments.some((c) => c.id === aComment.id))
  const draftA = readDraft(storage, 'keyA')
  assert.ok(draftA && draftA.comments.some((c) => c.id === aComment.id), 'A draft preserved under A key')
  const draftB = readDraft(storage, 'keyB')
  assert.ok(draftB && !draftB.comments.some((c) => c.id === aComment.id), 'B draft never contains A comment')

  // Reopening A recovers A's unsaved draft comment.
  store.setFile('keyA', [])
  assert.ok(store.comments.some((c) => c.id === aComment.id))
})
