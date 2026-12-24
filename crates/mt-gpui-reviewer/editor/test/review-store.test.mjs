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
