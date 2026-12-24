// Geometry for review comments. Node bounds are in the renderer's intrinsic slide space
// (the same units as `viewer.slideWidth` × `viewer.slideHeight`), and rects the person draws or
// reads are normalized to 0..1 so a comment stays on the same spot at any zoom level.

/** A press that moves less than this many CSS pixels counts as a click, not a selection. */
export const DRAG_THRESHOLD_PX = 6

const round = (value) => Math.round(value * 10000) / 10000

export function containsPoint(bounds, x, y) {
  return x >= bounds.x && x <= bounds.x + bounds.w && y >= bounds.y && y <= bounds.y + bounds.h
}

/** Overlap area of two rects; 0 when they only touch an edge or do not meet. */
export function intersectionArea(a, b) {
  const w = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x)
  const h = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y)
  return w > 0 && h > 0 ? w * h : 0
}

const area = (bounds) => Math.max(0, bounds.w) * Math.max(0, bounds.h)

/** A rect from two corner points, in any order. */
export function rectFromPoints(a, b) {
  return {
    x: Math.min(a.x, b.x),
    y: Math.min(a.y, b.y),
    w: Math.abs(a.x - b.x),
    h: Math.abs(a.y - b.y)
  }
}

/** The part of `rect` that lies on the slide, or null when nothing is left. */
export function clampRect(rect, slideWidth, slideHeight) {
  const x = Math.max(0, Math.min(slideWidth, rect.x))
  const y = Math.max(0, Math.min(slideHeight, rect.y))
  const right = Math.max(0, Math.min(slideWidth, rect.x + rect.w))
  const bottom = Math.max(0, Math.min(slideHeight, rect.y + rect.h))
  return right > x && bottom > y ? { x, y, w: right - x, h: bottom - y } : null
}

/** Slide-space bounds to 0..1 of the slide, rounded to four decimals. */
export function boundsToNorm(bounds, slideWidth, slideHeight) {
  if (!(slideWidth > 0) || !(slideHeight > 0)) return { x: 0, y: 0, w: 0, h: 0 }
  return {
    x: round(bounds.x / slideWidth),
    y: round(bounds.y / slideHeight),
    w: round(bounds.w / slideWidth),
    h: round(bounds.h / slideHeight)
  }
}

/** 0..1 of the slide back to slide-space bounds. */
export function normToBounds(norm, slideWidth, slideHeight) {
  return {
    x: norm.x * slideWidth,
    y: norm.y * slideHeight,
    w: norm.w * slideWidth,
    h: norm.h * slideHeight
  }
}

/**
 * A shape covering >90% of the slide with no text is a background plate: it would sit under
 * everything and swallow every click, so it is left out of hit testing.
 */
export function isBackgroundNode(node, slideWidth, slideHeight) {
  const slideArea = slideWidth * slideHeight
  if (!(slideArea > 0)) return false
  return area(node.bounds) > slideArea * 0.9 && !String(node.textPreview || '').trim()
}

/**
 * The node under a point: the smallest containing one, and among equal areas the last drawn
 * (topmost). Nodes flagged `background` or `hidden` never match.
 */
export function hitTest(nodes, x, y) {
  let best = null
  let bestArea = Infinity
  for (let index = 0; index < nodes.length; index++) {
    const node = nodes[index]
    if (!node || node.hidden || node.background) continue
    if (!containsPoint(node.bounds, x, y)) continue
    const nodeArea = area(node.bounds)
    // `>=` lets a later sibling win an exact tie: later nodes are drawn on top.
    if (nodeArea <= bestArea) {
      best = node
      bestArea = nodeArea
    }
  }
  return best
}

/** Every node the rect touches, smallest first; groups are not in the index, only their leaves. */
export function nodesInRect(nodes, rect) {
  const found = []
  for (const node of nodes) {
    if (!node || node.hidden || node.background) continue
    if (intersectionArea(rect, node.bounds) > 0) found.push(node)
  }
  return found.sort((a, b) => area(a.bounds) - area(b.bounds))
}

/** The flat, storable description of a node carried by a comment. */
export function summarizeNode(node) {
  return {
    id: node.id || '',
    name: node.name || '',
    type: node.type || 'unknown',
    textPreview: node.textPreview || ''
  }
}

const sameText = (a, b) => String(a || '').trim() === String(b || '').trim()

/**
 * Finds the new bounds of the node an element comment was written about, after the file was
 * saved again. The node key (type + id + name) is the strongest identity; a changed id with the
 * same name and type still matches, since PowerPoint renumbers freely. Returns the node or null.
 */
export function findCommentNode(comment, nodes) {
  if (!comment || comment.mode !== 'element' || !comment.node) return null
  const { id, name, type } = comment.node
  const candidates = nodes.filter((node) => !node.hidden && !node.background)
  let match = candidates.find((node) => node.id === id && node.name === name && node.type === type)
  if (!match && id) {
    const byId = candidates.filter((node) => node.id === id)
    match = byId.length === 1 ? byId[0] : null
  }
  if (!match && name) {
    const byName = candidates.filter((node) => node.name === name && node.type === type)
    match = byName.length === 1 ? byName[0] : null
  }
  if (!match && comment.node.textPreview) {
    const byText = candidates.filter(
      (node) => node.type === type && sameText(node.textPreview, comment.node.textPreview)
    )
    match = byText.length === 1 ? byText[0] : null
  }
  return match
}

/** Percent for a 0..1 value, as the review prompt prints it. */
export function formatPercent(value) {
  return `${(value * 100).toFixed(1)}%`
}