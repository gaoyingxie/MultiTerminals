import assert from 'node:assert/strict'
import { test } from 'node:test'
import {
  DRAG_THRESHOLD_PX,
  boundsToNorm,
  clampRect,
  containsPoint,
  findCommentNode,
  formatPercent,
  hitTest,
  intersectionArea,
  isBackgroundNode,
  nodesInRect,
  normToBounds,
  rectFromPoints,
  summarizeNode
} from '../src/hit-test.js'

const W = 960
const H = 540

const node = (id, x, y, w, h, extra = {}) => ({
  key: `shape:${id}:Shape ${id}`,
  id,
  name: `Shape ${id}`,
  type: 'shape',
  bounds: { x, y, w, h },
  textPreview: extra.text ?? '',
  hidden: false,
  background: false,
  ...extra
})

test('a click hits the smallest element containing the point', () => {
  const big = node('1', 0, 0, 800, 400, { text: 'background-ish card' })
  const small = node('2', 100, 100, 120, 60, { text: 'label' })
  assert.equal(hitTest([big, small], 130, 130).id, '2')
  assert.equal(hitTest([big, small], 700, 350).id, '1')
  assert.equal(hitTest([big, small], 900, 500), null)
})

test('on an exact tie the later, top-most element wins', () => {
  const first = node('1', 10, 10, 100, 100)
  const second = node('2', 10, 10, 100, 100)
  assert.equal(hitTest([first, second], 50, 50).id, '2')
})

test('hidden and background nodes are never hit', () => {
  const hidden = node('1', 0, 0, 100, 100, { hidden: true })
  const background = node('2', 0, 0, 900, 500, { background: true, text: '' })
  const real = node('3', 20, 20, 40, 40)
  assert.equal(hitTest([hidden, background, real], 50, 50).id, '3')
  assert.equal(hitTest([hidden, background], 50, 50), null)
})

test('a rect collects every element it touches, smallest first', () => {
  const a = node('1', 0, 0, 100, 100)
  const b = node('2', 40, 40, 40, 40)
  const c = node('3', 300, 300, 20, 20)
  const found = nodesInRect([a, b, c], { x: 30, y: 30, w: 100, h: 100 })
  assert.deepEqual(found.map((entry) => entry.id), ['2', '1'])
  // Touching an edge does not count.
  assert.deepEqual(nodesInRect([a], { x: 100, y: 0, w: 10, h: 10 }), [])
})

test('rects normalize to the slide and back, and clamp at the edges', () => {
  const norm = boundsToNorm({ x: 96, y: 54, w: 480, h: 270 }, W, H)
  assert.deepEqual(norm, { x: 0.1, y: 0.1, w: 0.5, h: 0.5 })
  assert.deepEqual(normToBounds(norm, W, H), { x: 96, y: 54, w: 480, h: 270 })
  assert.deepEqual(clampRect({ x: -50, y: -20, w: 100, h: 100 }, W, H), { x: 0, y: 0, w: 50, h: 80 })
  assert.equal(clampRect({ x: W + 10, y: 0, w: 100, h: 100 }, W, H), null)
  assert.deepEqual(rectFromPoints({ x: 10, y: 20 }, { x: 4, y: 50 }), { x: 4, y: 20, w: 6, h: 30 })
})

test('a full-slide element without text is a background plate and is filtered out', () => {
  const plate = { bounds: { x: 0, y: 0, w: W, h: H }, textPreview: '' }
  assert.equal(isBackgroundNode(plate, W, H), true)
  assert.equal(isBackgroundNode({ ...plate, textPreview: 'Title' }, W, H), false)
  assert.equal(isBackgroundNode({ bounds: { x: 0, y: 0, w: W / 2, h: H / 2 }, textPreview: '' }, W, H), false)
  assert.equal(containsPoint({ x: 0, y: 0, w: 10, h: 10 }, 10, 10), true)
  assert.equal(intersectionArea({ x: 0, y: 0, w: 10, h: 10 }, { x: 5, y: 5, w: 10, h: 10 }), 25)
})

test('a comment finds its element again by key, id, name or text', () => {
  const nodes = [node('5', 0, 0, 100, 100, { text: 'Revenue' }), node('6', 200, 200, 100, 100, { text: 'Costs' })]
  const comment = { mode: 'element', node: { id: '5', name: 'Shape 5', type: 'shape', textPreview: 'Revenue' } }
  assert.equal(findCommentNode(comment, nodes).id, '5')

  const renamed = { mode: 'element', node: { id: '5', name: 'Renamed', type: 'shape', textPreview: 'Revenue' } }
  assert.equal(findCommentNode(renamed, nodes).id, '5')

  const renamedBoth = { mode: 'element', node: { id: '99', name: 'Shape 5', type: 'shape', textPreview: 'Revenue' } }
  assert.equal(findCommentNode(renamedBoth, nodes).id, '5')

  const textOnly = { mode: 'element', node: { id: '99', name: 'Other', type: 'shape', textPreview: 'Costs' } }
  assert.equal(findCommentNode(textOnly, nodes).id, '6')

  const missing = { mode: 'element', node: { id: '77', name: 'Gone', type: 'shape', textPreview: 'Nothing here' } }
  assert.equal(findCommentNode(missing, nodes), null)
  assert.equal(findCommentNode({ mode: 'area', node: null }, nodes), null)
})

test('summaries keep only what a comment stores, and drag threshold stays at 6px', () => {
  assert.deepEqual(
    summarizeNode({ id: '1', name: 'Title', type: 'shape', textPreview: 'Hi', bounds: { x: 0, y: 0, w: 1, h: 1 }, path: 'x', key: 'y' }),
    { id: '1', name: 'Title', type: 'shape', textPreview: 'Hi' }
  )
  assert.equal(DRAG_THRESHOLD_PX, 6)
  assert.equal(formatPercent(0.1234), '12.3%')
})