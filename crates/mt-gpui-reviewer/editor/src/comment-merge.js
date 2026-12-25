// Pure merge + localStorage draft helpers for comment persistence.
//
// The Rust ledger (`saveComments` / `loadComments`) is the durable store, but WebView2
// teardown or window close can drop in-flight IPC or skip `pagehide`. Every local
// mutation therefore writes a draft synchronously to `localStorage` (origin
// `http://mtpptx.localhost`) and reconciles it into the ledger on next `setFile`.

export const DRAFT_VERSION = 1
const DRAFT_KEY_PREFIX = 'mt-pptx-review-draft:v1:'

function finiteOr(value, fallback) {
  return Number.isFinite(value) ? value : fallback
}

function stampOf(comment) {
  return finiteOr(comment?.updatedAt, finiteOr(comment?.createdAt, 0))
}

function sortOrder(a, b) {
  return finiteOr(a.createdAt, 0) - finiteOr(b.createdAt, 0) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)
}

function comparableKey(comment) {
  return JSON.stringify([
    String(comment.id),
    comment.slideIndex,
    comment.mode,
    comment.node ?? null,
    Array.isArray(comment.elements) ? comment.elements : [],
    comment.rectNorm ?? null,
    String(comment.text ?? ''),
    comment.status ?? 'pending',
    Boolean(comment.elementChanged),
    finiteOr(comment.createdAt, 0),
    comment.sentAt ?? null,
    stampOf(comment)
  ])
}

/**
 * Union-merge `draft` into `ledger` by comment `id`:
 * - draft-only ids are added;
 * - for a shared id, the side with the newer `updatedAt` (falling back to `createdAt`)
 *   wins; exact ties keep the `ledger` entry (so a clean draft is a no-op);
 * - ids listed in `draft.deletedIds` are removed so deletions made before a crash
 *   or teardown do not resurrect from the ledger;
 * - ledger-only ids not listed in `deletedIds` are preserved.
 */
export function mergeComments(ledger, draft) {
  const ledgerList = Array.isArray(ledger) ? ledger : []
  const isRecord = !Array.isArray(draft) && Boolean(draft && typeof draft === 'object')
  const draftList = Array.isArray(draft) ? draft : Array.isArray(draft?.comments) ? draft.comments : []
  const deleted = new Set(
    isRecord && Array.isArray(draft.deletedIds) ? draft.deletedIds.map(String) : []
  )

  const byId = new Map()
  for (const item of ledgerList) {
    if (!item || typeof item !== 'object' || item.id === undefined || item.id === null) continue
    const id = String(item.id)
    if (!byId.has(id)) byId.set(id, item)
  }
  for (const item of draftList) {
    if (!item || typeof item !== 'object' || item.id === undefined || item.id === null) continue
    const id = String(item.id)
    deleted.delete(id)
    const existing = byId.get(id)
    if (!existing || stampOf(item) > stampOf(existing)) {
      byId.set(id, item)
    }
  }
  for (const id of deleted) byId.delete(id)
  return [...byId.values()].sort(sortOrder)
}

/** Whether two normalized comment lists hold the exact same persisted comments. */
export function commentsEquivalent(a, b) {
  const left = (Array.isArray(a) ? a : []).map(comparableKey).sort()
  const right = (Array.isArray(b) ? b : []).map(comparableKey).sort()
  if (left.length !== right.length) return false
  for (let i = 0; i < left.length; i++) {
    if (left[i] !== right[i]) return false
  }
  return true
}

export function draftStorageKey(fileKey) {
  return DRAFT_KEY_PREFIX + String(fileKey || '')
}

/** Safely obtain `localStorage`; sandboxed iframes throw SecurityError on access. */
export function defaultDraftStorage(host = globalThis) {
  try {
    const storage = host?.localStorage
    if (!storage || typeof storage.getItem !== 'function' || typeof storage.setItem !== 'function') {
      return null
    }
    return storage
  } catch {
    return null
  }
}

export function readDraft(storage, fileKey) {
  if (!storage || !fileKey) return null
  try {
    const raw = storage.getItem(draftStorageKey(fileKey))
    if (!raw) return null
    const parsed = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || !Array.isArray(parsed.comments)) return null
    return {
      version: finiteOr(parsed.version, DRAFT_VERSION),
      updatedAt: finiteOr(parsed.updatedAt, 0),
      dirty: Boolean(parsed.dirty),
      deletedIds: Array.isArray(parsed.deletedIds) ? parsed.deletedIds.map(String) : [],
      comments: parsed.comments
    }
  } catch {
    return null
  }
}

/** Synchronous best-effort draft write; quota errors are swallowed, never thrown. */
export function writeDraft(storage, fileKey, record) {
  if (!storage || !fileKey) return false
  try {
    storage.setItem(
      draftStorageKey(fileKey),
      JSON.stringify({
        version: DRAFT_VERSION,
        updatedAt: finiteOr(record?.updatedAt, Date.now()),
        dirty: Boolean(record?.dirty),
        deletedIds: Array.isArray(record?.deletedIds) ? record.deletedIds.map(String) : [],
        comments: Array.isArray(record?.comments) ? record.comments : []
      })
    )
    return true
  } catch {
    return false
  }
}
