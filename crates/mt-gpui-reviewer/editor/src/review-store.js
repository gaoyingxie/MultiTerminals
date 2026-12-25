// The comment list of the open presentation. Comments survive a hot reload (the file's identity
// stays the same), and every change is announced so the overlay, the panel and the saved copy in
// the worker's store stay in step.
//
// Persistence safety: every local mutation synchronously writes a `localStorage` draft before
// notifying listeners, even when `loaded` is still false or `fileKey` is not yet known (in-memory
// dirty state is then flushed as soon as `setFile` resolves the key). `setFile` unions the ledger
// with any surviving local draft and pre-load in-memory edits by comment `id`.

import {
  commentsEquivalent,
  defaultDraftStorage,
  draftStorageKey,
  mergeComments,
  readDraft,
  writeDraft
} from './comment-merge.js'

export { mergeComments, commentsEquivalent, draftStorageKey }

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

function normalized(comment, now = Date.now()) {
  const createdAt = Number.isFinite(comment.createdAt) ? comment.createdAt : now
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
    createdAt,
    updatedAt: Number.isFinite(comment.updatedAt) ? comment.updatedAt : createdAt,
    sentAt: Number.isFinite(comment.sentAt) ? comment.sentAt : null,
    elementChanged: Boolean(comment.elementChanged)
  }
}

/**
 * `onChange(reason)` fires after every change with reasons `load`, `add`, `update`, `delete`,
 * `status` or `relocate`. By the time `onChange` runs, the `localStorage` draft is already
 * persisted for this mutation; listeners only handle ledger persistence (`saveComments`).
 */
export function createCommentStore(onChange = () => {}, options = {}) {
  let comments = []
  let fileKey = null
  let loaded = false
  let dirty = false
  let revision = 0
  let savedAt = null
  let deletedIds = new Set()

  const storage = 'storage' in options ? options.storage : defaultDraftStorage()
  const now = typeof options.now === 'function' ? options.now : () => Date.now()
  const changed = (reason) => onChange(reason)
  const sortComments = () =>
    comments.sort((a, b) => a.createdAt - b.createdAt || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))

  const persistDraft = () => {
    if (!fileKey) return false
    return writeDraft(storage, fileKey, {
      updatedAt: now(),
      dirty,
      deletedIds: [...deletedIds],
      comments
    })
  }

  const markMutated = (reason) => {
    dirty = true
    revision += 1
    // Zero-delay localStorage backup BEFORE debounce / IPC / teardown can run.
    persistDraft()
    changed(reason)
  }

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
    get dirty() {
      return dirty
    },
    get dirtyWhileUnloaded() {
      return dirty && (!loaded || !fileKey)
    },
    get revision() {
      return revision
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
    /** Synchronously flush the current in-memory draft to localStorage (pagehide / host flush). */
    persistDraftNow() {
      return persistDraft()
    },
    /**
     * Marks the ledger save of `savedRevision` (the store revision captured when the save
     * request was sent) as confirmed. Returns true when the store is now fully clean;
     * returns false when newer edits arrived while saving (keeping `dirty` for the next save).
     */
    markSaved(savedRevision) {
      savedAt = now()
      if (Number.isFinite(savedRevision) && savedRevision !== revision) {
        dirty = true
        persistDraft()
        return false
      }
      dirty = false
      deletedIds = new Set()
      persistDraft()
      return true
    },
    /**
     * Switches to a file's stored comments. Local comments written while this file was
     * still being identified are union-merged (never overwritten), surviving localStorage
     * drafts from a prior teardown are recovered, and deletions are respected. When `dirty`
     * is true after `setFile`, listeners must persist the merged result via `saveComments`.
     */
    setFile(key, incoming, meta = {}) {
      if (fileKey && key && fileKey !== key) {
        // Switching to a different file on the same page: flush the old file's draft
        // under its own key and never carry its comments into the new file.
        persistDraft()
        comments = []
        deletedIds = new Set()
        dirty = false
      }
      const localBeforeLoad = comments.slice()
      const localDeleted = [...deletedIds]
      const ledgerList = (Array.isArray(incoming) ? incoming : [])
        .filter(validComment)
        .map((item) => normalized(item, now()))
        .sort((a, b) => a.createdAt - b.createdAt || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))

      fileKey = key
      loaded = true

      const withLocal = localBeforeLoad.length || localDeleted.length
        ? mergeComments(ledgerList, { comments: localBeforeLoad, deletedIds: localDeleted })
        : ledgerList
      const draft = readDraft(storage, key)
      const merged = draft ? mergeComments(withLocal, draft) : withLocal

      deletedIds = new Set([
        ...localDeleted,
        ...(draft && Array.isArray(draft.deletedIds) ? draft.deletedIds : [])
      ].filter((id) => !merged.some((comment) => comment.id === id)))

      comments = merged
      sortComments()
      dirty = !commentsEquivalent(comments, ledgerList)
      if (Number.isFinite(meta?.updatedAt)) savedAt = meta.updatedAt
      revision += 1
      persistDraft()
      changed('load')
    },
    add(fields) {
      const stamp = now()
      const comment = normalized({
        ...fields,
        id: makeId(),
        status: STATUS.pending,
        createdAt: stamp,
        updatedAt: stamp
      }, stamp)
      comments.push(comment)
      sortComments()
      markMutated('add')
      return comment
    },
    update(id, patch) {
      const comment = comments.find((candidate) => candidate.id === id)
      if (!comment) return null
      Object.assign(comment, patch)
      comment.updatedAt = now()
      if (typeof comment.text === 'string') comment.text = comment.text.slice(0, MAX_TEXT)
      markMutated('update')
      return comment
    },
    remove(id) {
      const before = comments.length
      comments = comments.filter((comment) => comment.id !== id)
      if (comments.length !== before) {
        deletedIds.add(String(id))
        markMutated('delete')
      }
    },
    markSent(ids) {
      const stamps = new Set(ids)
      let touched = false
      for (const comment of comments) {
        if (stamps.has(comment.id) && comment.status !== STATUS.resolved) {
          comment.status = STATUS.sent
          comment.sentAt = now()
          comment.updatedAt = comment.sentAt
          touched = true
        }
      }
      if (touched) markMutated('status')
    },
    /** Wraps a round up: every sent comment becomes resolved. Returns how many changed. */
    resolveAllSent() {
      let count = 0
      const stamp = now()
      for (const comment of comments) {
        if (comment.status === STATUS.sent) {
          comment.status = STATUS.resolved
          comment.updatedAt = stamp
          count += 1
        }
      }
      if (count > 0) markMutated('status')
      return count
    },
    /** Drops every resolved comment, so the remaining list (and its numbering) starts fresh. */
    clearResolved() {
      const before = comments.length
      const removedIds = comments.filter((comment) => comment.status === STATUS.resolved).map((c) => c.id)
      comments = comments.filter((comment) => comment.status !== STATUS.resolved)
      const removed = before - comments.length
      if (removed > 0) {
        for (const id of removedIds) deletedIds.add(String(id))
        markMutated('delete')
      }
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
      comment.updatedAt = now()
      markMutated('status')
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
      if (touched) {
        const stamp = now()
        for (const comment of comments) {
          if (comment.status !== STATUS.resolved && comment.mode === 'element') comment.updatedAt = stamp
        }
        markMutated('relocate')
      }
    }
  }
}
