// The canvas half of Review mode: hover highlighting, click-to-pick and drag-to-select on the
// rendered slide, plus the comment outlines and numbered badges drawn above each slide.
//
// Anchors are positioned from the stage element's bounding rect, so the 0..1 coordinates in a
// comment stay correct at every zoom level: the renderer scales the whole slide with a CSS
// transform and reports its bounds in the slide's intrinsic pixels.
import { DRAG_THRESHOLD_PX, boundsToNorm, clampRect, hitTest, nodesInRect, rectFromPoints, summarizeNode } from './hit-test.js'
import { STATUS } from './review-store.js'

const TYPE_NAME = { shape: 'Shape', picture: 'Picture', table: 'Table', chart: 'Chart', group: 'Group', unknown: 'Element' }
const MIN_AREA_NORM = 0.004
const AREA_SUMMARY_LIMIT = 12

const element = (tag, className) => {
  const node = document.createElement(tag)
  if (className) node.className = className
  return node
}

export function createReviewOverlay(options) {
  const {
    viewport, slides, layer, hover, dragBox, frameLayer, anchors, bubble, bubbleTitle, bubbleMeta, bubbleText,
    bubbleSave, bubbleClose,
    getViewer, getCurrentSlide, getNodes, getComments, getSelectedId, getShowSent, callbacks
  } = options

  let enabled = false
  let hoverNode = null
  let drag = null
  let bubbleDraft = null
  let frameRequest = 0
  let moveRequest = 0
  let lastMove = null
  // A comment the person asked to locate: shown (and flashed) on the canvas even when its status
  // would otherwise keep it off it, then gone again so the canvas goes back to the pending round.
  let focusId = null
  let focusTimer = 0

  const viewerOf = () => getViewer()

  /** The mounted stage element and slide index under an event, or null outside any slide. */
  function stageFromEvent(event) {
    const target = event.target instanceof Element ? event.target : null
    const item = target?.closest('[data-slide-index]') ?? null
    if (!item) return null
    const stage = item.firstElementChild?.firstElementChild
    if (!(stage instanceof HTMLElement)) return null
    const viewer = viewerOf()
    if (!viewer) return null
    const rect = stage.getBoundingClientRect()
    if (!(rect.width > 0) || !(rect.height > 0)) return null
    return { index: Number(item.dataset.slideIndex), stage, rect, viewer }
  }

  function stageForSlide(index) {
    const viewer = viewerOf()
    if (!viewer) return null
    const item = slides.querySelector(`[data-slide-index="${index}"]`)
    const stage = item?.firstElementChild?.firstElementChild
    if (!(stage instanceof HTMLElement)) return null
    const rect = stage.getBoundingClientRect()
    if (!(rect.width > 0) || !(rect.height > 0)) return null
    return { index, stage, rect, viewer }
  }

  /** Pointer position in slide pixels and 0..1, clamped to the slide. */
  function pointOnSlide(event, info) {
    const nx = Math.min(1, Math.max(0, (event.clientX - info.rect.left) / info.rect.width))
    const ny = Math.min(1, Math.max(0, (event.clientY - info.rect.top) / info.rect.height))
    return { x: nx * info.viewer.slideWidth, y: ny * info.viewer.slideHeight, nx, ny }
  }

  /** Slide bounds to the layer's coordinate space (the content box, which does not scroll). */
  function toLayerBounds(bounds, info) {
    const layerRect = layer.getBoundingClientRect()
    const sx = info.rect.width / info.viewer.slideWidth
    const sy = info.rect.height / info.viewer.slideHeight
    return {
      left: info.rect.left - layerRect.left + bounds.x * sx,
      top: info.rect.top - layerRect.top + bounds.y * sy,
      width: bounds.w * sx,
      height: bounds.h * sy
    }
  }

  function place(box, bounds, info) {
    const placed = toLayerBounds(bounds, info)
    box.style.left = `${placed.left}px`
    box.style.top = `${placed.top}px`
    box.style.width = `${Math.max(2, placed.width)}px`
    box.style.height = `${Math.max(2, placed.height)}px`
  }

  function labelFor(node) {
    const type = TYPE_NAME[node.type] ?? 'Element'
    const text = String(node.textPreview || '').trim()
    return text ? `${type} · "${text.slice(0, 48)}"` : `${type} · ${node.name || node.id || 'Unnamed'}`
  }

  // -------------------------------------------------------------------------
  // Hover

  function hideHover() {
    hoverNode = null
    hover.hidden = true
  }

  function paintHover(info, point) {
    const nodes = getNodes(info.index)
    const node = hitTest(nodes, point.x, point.y)
    if (!node) {
      hideHover()
      return
    }
    hoverNode = node
    hover.hidden = false
    place(hover, node.bounds, info)
    hover.dataset.label = labelFor(node)
  }

  // -------------------------------------------------------------------------
  // Drag selection

  function paintDrag() {
    if (!drag) return
    const bounds = rectFromPoints(drag.start, drag.current)
    place(dragBox, bounds, drag.info)
    dragBox.hidden = false
    const nodes = nodesInRect(getNodes(drag.info.index), bounds)
    frameLayer.replaceChildren()
    for (const node of nodes.slice(0, 60)) {
      const outline = element('div', 'rv-covered-box')
      place(outline, node.bounds, drag.info)
      frameLayer.append(outline)
    }
  }

  function clearDrag() {
    drag = null
    dragBox.hidden = true
    frameLayer.replaceChildren()
  }

  // -------------------------------------------------------------------------
  // Comment bubble

  function openBubble(draft, anchor) {
    bubbleDraft = draft
    bubbleTitle.textContent = draft.mode === 'element' ? labelFor(draft.node) : `Area · ${draft.elements.length} element${draft.elements.length === 1 ? '' : 's'}`
    bubbleMeta.textContent = `Slide ${draft.slideIndex + 1}`
    bubbleText.value = ''
    bubble.hidden = false
    const layerRect = layer.getBoundingClientRect()
    const width = bubble.offsetWidth || 288
    const height = bubble.offsetHeight || 170
    let left = anchor.clientX - layerRect.left + 14
    let top = anchor.clientY - layerRect.top + 14
    if (left + width > layerRect.width - 8) left = Math.max(8, layerRect.width - width - 8)
    if (top + height > layerRect.height - 8) top = Math.max(8, layerRect.height - height - 8)
    bubble.style.left = `${left}px`
    bubble.style.top = `${top}px`
    bubbleText.focus()
  }

  function closeBubble() {
    bubbleDraft = null
    bubble.hidden = true
    bubbleText.value = ''
  }

  function commitBubble() {
    if (!bubbleDraft) return
    const text = bubbleText.value.trim()
    if (!text) {
      bubbleText.focus()
      return
    }
    const draft = bubbleDraft
    closeBubble()
    callbacks.onCommit(draft, text)
  }

  // -------------------------------------------------------------------------
  // Stored comments

  /**
   * Anchors stay quiet between rounds: only the comments of the round being written (pending) are
   * drawn. Sent comments join them when the person turns "Show sent on canvas" on, and the one comment
   * being located is always shown while it is focused.
   */
  function visibleOnCanvas(comment) {
    if (comment.id === focusId) return true
    if (comment.status === STATUS.pending) return true
    return Boolean(getShowSent?.()) && comment.status === STATUS.sent
  }

  function renderAnchors() {
    anchors.replaceChildren()
    if (!enabled) return
    const info = stageForSlide(getCurrentSlide())
    if (!info) return
    for (const comment of getComments()) {
      if (comment.slideIndex !== info.index) continue
      if (!visibleOnCanvas(comment)) continue
      const box = element('div', `rv-anchor rv-${comment.mode} rv-${comment.status}`)
      if (comment.id === focusId) {
        // The located comment stays drawn and keeps its flash while focused, even if a scroll or
        // resize re-renders the anchors underneath it.
        box.classList.add('rv-focused', 'rv-flash')
      }
      if (comment.id === getSelectedId()) box.classList.add('rv-selected')
      if (comment.elementChanged) box.classList.add('rv-changed')
      place(box, {
        x: comment.rectNorm.x * info.viewer.slideWidth,
        y: comment.rectNorm.y * info.viewer.slideHeight,
        w: comment.rectNorm.w * info.viewer.slideWidth,
        h: comment.rectNorm.h * info.viewer.slideHeight
      }, info)
      box.dataset.id = comment.id
      box.title = `#${comment.number} · ${comment.text || '(no text)'}${comment.elementChanged ? ' · element changed' : ''}`
      const badge = element('span', 'rv-badge')
      badge.textContent = `#${comment.number}`
      badge.dataset.tip = `#${comment.number} · ${comment.text.replace(/\s+/g, ' ').slice(0, 120) || '(no text)'}`
      badge.addEventListener('pointerdown', (event) => event.stopPropagation())
      badge.addEventListener('click', (event) => {
        event.preventDefault()
        event.stopPropagation()
        callbacks.onSelect(comment.id)
      })
      box.append(badge)
      anchors.append(box)
    }
  }

  function scheduleAnchorRefresh() {
    if (!enabled) return
    cancelAnimationFrame(frameRequest)
    frameRequest = requestAnimationFrame(() => {
      renderAnchors()
      hideHover()
    })
  }

  // -------------------------------------------------------------------------
  // Pointer handling

  function onPointerDown(event) {
    if (!enabled || event.button !== 0 || bubbleDraft) return
    const info = stageFromEvent(event)
    if (!info) return
    event.preventDefault()
    try {
      viewport.setPointerCapture(event.pointerId)
    } catch {}
    const point = pointOnSlide(event, info)
    drag = {
      pointerId: event.pointerId,
      info,
      startClient: { x: event.clientX, y: event.clientY },
      start: { x: point.x, y: point.y },
      current: { x: point.x, y: point.y },
      moved: false
    }
    hideHover()
  }

  function onPointerMove(event) {
    if (!enabled || bubbleDraft) return
    if (drag) {
      if (event.pointerId !== drag.pointerId) return
      const dx = event.clientX - drag.startClient.x
      const dy = event.clientY - drag.startClient.y
      if (!drag.moved && Math.hypot(dx, dy) < DRAG_THRESHOLD_PX) return
      drag.moved = true
      const point = pointOnSlide(event, drag.info)
      drag.current = { x: point.x, y: point.y }
      cancelAnimationFrame(moveRequest)
      moveRequest = requestAnimationFrame(paintDrag)
      return
    }
    lastMove = event
    cancelAnimationFrame(moveRequest)
    moveRequest = requestAnimationFrame(() => {
      if (!lastMove || drag || bubbleDraft) return
      const info = stageFromEvent(lastMove)
      if (!info) {
        hideHover()
        return
      }
      paintHover(info, pointOnSlide(lastMove, info))
    })
  }

  function onPointerUp(event) {
    if (!enabled) return
    if (!drag) return
    if (event.pointerId !== drag.pointerId) return
    const current = drag
    clearDrag()
    try {
      viewport.releasePointerCapture(event.pointerId)
    } catch {}
    const info = current.info
    if (!current.moved) {
      const point = pointOnSlide(event, info)
      const node = hitTest(getNodes(info.index), point.x, point.y)
      if (node) {
        const rectNorm = boundsToNorm(node.bounds, info.viewer.slideWidth, info.viewer.slideHeight)
        openBubble({ slideIndex: info.index, mode: 'element', node: summarizeNode(node), elements: [], rectNorm }, event)
      }
      return
    }
    const bounds = rectFromPoints(current.start, current.current)
    const clamped = clampRect(bounds, info.viewer.slideWidth, info.viewer.slideHeight)
    if (!clamped) return
    const rectNorm = boundsToNorm(clamped, info.viewer.slideWidth, info.viewer.slideHeight)
    if (rectNorm.w * rectNorm.h < MIN_AREA_NORM) return
    const covered = nodesInRect(getNodes(info.index), clamped)
      .slice(0, AREA_SUMMARY_LIMIT)
      .map(summarizeNode)
    openBubble({ slideIndex: info.index, mode: 'area', node: null, elements: covered, rectNorm }, event)
  }

  function onPointerCancel() {
    if (drag) clearDrag()
  }

  // A click in review mode belongs to the reviewer, never to the slide's own links or actions.
  function swallowClick(event) {
    if (!enabled) return
    event.preventDefault()
    event.stopPropagation()
  }

  // -------------------------------------------------------------------------
  // Public surface

  viewport.addEventListener('pointerdown', onPointerDown, true)
  viewport.addEventListener('pointermove', onPointerMove, true)
  viewport.addEventListener('pointerup', onPointerUp, true)
  viewport.addEventListener('pointercancel', onPointerCancel, true)
  viewport.addEventListener('click', swallowClick, true)
  viewport.addEventListener('scroll', scheduleAnchorRefresh, { passive: true })
  new ResizeObserver(scheduleAnchorRefresh).observe(viewport)

  bubbleSave.addEventListener('click', commitBubble)
  bubbleClose.addEventListener('click', closeBubble)
  bubbleText.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && (event.metaKey || event.ctrlKey)) {
      event.preventDefault()
      commitBubble()
    } else if (event.key === 'Escape') {
      event.preventDefault()
      closeBubble()
    }
  })

  return {
    isOpen: () => enabled,
    isBubbleOpen: () => bubbleDraft !== null,
    setMode(on) {
      enabled = Boolean(on)
      layer.setAttribute('aria-hidden', String(!enabled))
      if (!enabled) {
        focusId = null
        clearTimeout(focusTimer)
        focusTimer = 0
        hideHover()
        clearDrag()
        closeBubble()
      }
      renderAnchors()
    },
    refresh() {
      if (!enabled) {
        renderAnchors()
        return
      }
      renderAnchors()
      hideHover()
    },
    /**
     * Shows one comment's anchor for a moment — used by "Locate" from the panel, which must reach
     * sent and resolved comments too — and flashes it. The canvas is clean again afterwards.
     */
    flash(id) {
      focusId = id
      clearTimeout(focusTimer)
      renderAnchors()
      focusTimer = setTimeout(() => {
        focusTimer = 0
        focusId = null
        renderAnchors()
      }, 1800)
    },
    /** Drops a located comment's temporary anchor, e.g. when another card is picked. */
    clearFocus() {
      if (focusId === null) return
      focusId = null
      clearTimeout(focusTimer)
      focusTimer = 0
      renderAnchors()
    },
    closeBubble
  }
}