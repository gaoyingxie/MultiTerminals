// The comment list of the open presentation. Comments survive a hot reload (the file's identity
// stays the same), and every change is announced so the overlay, the panel and the saved copy in
// the worker's store stay in step.

export const STATUS = Object.freeze({ pending: 'pending', sent: 'sent', resolved: 'resolved' })

export const STATUS_LABEL = Object.freeze({ pending: 'Pending', sent: 'Sent', resolved: 'Resolved' })
export const MODE_LABEL = Object.freeze({ element: 'Element', area: 'Area' })

const MAX_TEXT = 8000

function makeId() {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`
}

function validComment(value) {
  if (!value || typeof value !== 'object') return false
  if (!Number.isInteger(value.slideIndex) || value.slideIndex < 0) return false
  if (value.mode !== 'element' && value.mode !== 'area') return false
  const rect = value.rectNorm
  if (!rect || !['x', 'y', 'w', 'h'].every((key) => Number.isFinite(rect[key]))) return false
  return typeof value.text === 'string'
}

function normalized(comment) {
  return {
    id: String(comment.id || makeId()),
    slideIndex: comment.slideIndex,
    mode: comment.mode,
    node: comment.mode === 'element' && comment.node ? { ...comment.node } : null,
    elements: Array.isArray(comment.elements) ? comment.elements.filter(Boolean).map((node) => ({ ...node })) : [],
    rectNorm: {
      x: Number(comment.rectNorm.x),
      y: Number(comment.rectNorm.y),
      w: Number(comment.rectNorm.w),
      h: Number(comment.rectNorm.h)
    },
    text: String(comment.text ?? '').slice(0, MAX_TEXT),
    status: Object.values(STATUS).includes(comment.status) ? comment.status : STATUS.pending,
    createdAt: Number.isFinite(comment.createdAt) ? comment.createdAt : Date.now(),
    sentAt: Number.isFinite(comment.sentAt) ? comment.sentAt : null,
    elementChanged: Boolean(comment.elementChanged)
  }
}

/**
 * `onChange(reason)` fires after every change with reasons `load`, `add`, `update`, `delete` or
 * `status`; only the first is not worth writing back to the worker.
 */
export function createCommentStore(onChange = () => {}) {
  let comments = []
  let fileKey = null
  let loaded = false

  const changed = (reason) => onChange(reason)
  const sortComments = () =>
    comments.sort((a, b) => a.createdAt - b.createdAt || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))

  return {
    get comments() {
      return comments
    },
    get fileKey() {
      return fileKey
    },
    get loaded() {
      return loaded
    },
    /** Number of a comment in the whole file, as the canvas badge and the prompt show it. */
    numberOf(id) {
      return comments.findIndex((comment) => comment.id === id) + 1
    },
    numbered() {
      return comments.map((comment, index) => ({ ...comment, number: index + 1 }))
    },
    filter({ slideIndex = null, status = 'any' } = {}) {
      return comments.filter(
        (comment) => (slideIndex === null || comment.slideIndex === slideIndex) && (status === 'any' || comment.status === status)
      )
    },
    pending() {
      return comments.filter((comment) => comment.status === STATUS.pending)
    },
    /**
     * Switches to a file's stored comments. Local comments written while the file was still being
     * identified are kept, so nothing typed during startup is lost.
     */
    setFile(key, incoming) {
      fileKey = key
      loaded = true
      const list = Array.isArray(incoming) ? incoming.filter(validComment).map(normalized) : []
      const seen = new Set(list.map((comment) => comment.id))
      for (const comment of comments) if (!seen.has(comment.id)) list.push(comment)
      comments = list
      sortComments()
      changed('load')
    },
    add(fields) {
      const comment = normalized({
        ...fields,
        id: makeId(),
        status: STATUS.pending,
        createdAt: Date.now()
      })
      comments.push(comment)
      sortComments()
      changed('add')
      return comment
    },
    update(id, patch) {
      const comment = comments.find((candidate) => candidate.id === id)
      if (!comment) return null
      Object.assign(comment, patch)
      if (typeof comment.text === 'string') comment.text = comment.text.slice(0, MAX_TEXT)
      changed('update')
      return comment
    },
    remove(id) {
      const before = comments.length
      comments = comments.filter((comment) => comment.id !== id)
      if (comments.length !== before) changed('delete')
    },
    markSent(ids) {
      const stamps = new Set(ids)
      let touched = false
      for (const comment of comments) {
        if (stamps.has(comment.id) && comment.status !== STATUS.resolved) {
          comment.status = STATUS.sent
          comment.sentAt = Date.now()
          touched = true
        }
      }
      if (touched) changed('status')
    },
    /** Wraps a round up: every sent comment becomes resolved. Returns how many changed. */
    resolveAllSent() {
      let count = 0
      for (const comment of comments) {
        if (comment.status === STATUS.sent) {
          comment.status = STATUS.resolved
          count += 1
        }
      }
      if (count > 0) changed('status')
      return count
    },
    /** Drops every resolved comment, so the remaining list (and its numbering) starts fresh. */
    clearResolved() {
      const before = comments.length
      comments = comments.filter((comment) => comment.status !== STATUS.resolved)
      const removed = before - comments.length
      if (removed > 0) changed('delete')
      return removed
    },
    setResolved(id, resolved) {
      const comment = comments.find((candidate) => candidate.id === id)
      if (!comment) return null
      if (resolved) {
        comment.status = STATUS.resolved
      } else {
        // Reopening a comment that was already sent keeps it sent, so it is not sent twice.
        comment.status = comment.sentAt ? STATUS.sent : STATUS.pending
      }
      changed('status')
      return comment
    },
    /**
     * After a save outside the editor, asks `relocator(comment)` for `{ rectNorm, node }` of the
     * comment's element in the new version, or null when it is gone. Comments that cannot be found
     * keep their old rectangle and are flagged so the card can say the element changed.
     */
    relocate(relocator) {
      let touched = false
      for (const comment of comments) {
        if (comment.status === STATUS.resolved || comment.mode !== 'element') continue
        const found = relocator(comment)
        if (found && found.rectNorm) {
          comment.rectNorm = found.rectNorm
          if (found.node) comment.node = found.node
          comment.elementChanged = false
          touched = true
        } else if (!comment.elementChanged) {
          comment.elementChanged = true
          touched = true
        }
      }
      if (touched) changed('relocate')
    }
  }
}