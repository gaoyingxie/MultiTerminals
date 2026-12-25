// MultiTerminals WebView2 bridge for the vendored Presentation Reviewer editor.
//
// In MultiTerminals, the Rust `mtpptx` protocol injects `window.__MT_REVIEWER_BOOT__`
// (`{ token, version }`) in `<head>` before the editor bundle executes. This module
// supplies the `window.orca` surface expected by `editor.js` and `plugin-request.js`,
// using `fetch('/doc?token=…&v=N')` for binary presentation delivery and
// `window.ipc.postMessage` + `window.__mtReviewerResolve` for token-checked RPC.

const ALLOWED_THEME_KEYS = new Set([
  '--orca-background',
  '--orca-foreground',
  '--orca-muted',
  '--orca-muted-foreground',
  '--orca-border',
  '--orca-accent',
  '--orca-ring'
])

function bootFrom(host) {
  const boot = host?.__MT_REVIEWER_BOOT__
  let token = typeof boot?.token === 'string' ? boot.token : ''
  let version = Number.isSafeInteger(boot?.version) && boot.version > 0 ? boot.version : 1
  const docBaseUrl = typeof boot?.docBaseUrl === 'string' ? boot.docBaseUrl : ''
  if (!token && typeof host?.location?.search === 'string') {
    try {
      const params = new URLSearchParams(host.location.search)
      token = params.get('token') || ''
      const parsed = Number.parseInt(params.get('v') || '', 10)
      if (Number.isSafeInteger(parsed) && parsed > 0) version = parsed
    } catch {
      // Ignore malformed location.search.
    }
  }
  return { token, version, docBaseUrl }
}

/**
 * Create a testable bridge instance bound to `host` (typically `globalThis` in WebView2
 * or a plain fake object in pure-Node unit tests).
 */
export function createMtBridge(host) {
  const boot = bootFrom(host)
  const token = boot.token
  const docBaseUrl = boot.docBaseUrl.replace(/\/+$/, '')
  let currentVersion = boot.version
  let nextRequestId = 0
  let fetchSeq = 0
  let initialFetchStarted = false
  let lastDoc = null

  const docListeners = new Set()
  const pending = new Map()

  function notifyDocError(message) {
    const text = String(message || 'Reload failed')
    try {
      host.__mtReviewerOnDocError?.(text)
    } catch {
      // Ignore listener errors.
    }
  }

  function emitDoc(doc) {
    lastDoc = doc
    for (const listener of docListeners) {
      try {
        listener(doc)
      } catch {
        // Isolate individual listener errors.
      }
    }
  }

  async function fetchDocument(version) {
    const seq = ++fetchSeq
    const ver = Number(version)
    if (!Number.isSafeInteger(ver) || ver <= 0) return
    if (!token) {
      notifyDocError('Presentation Reviewer session token is missing.')
      return
    }
    const fetcher = typeof host.fetch === 'function' ? host.fetch.bind(host) : null
    if (!fetcher) {
      notifyDocError('Fetch API is unavailable in the reviewer frame.')
      return
    }
    const url = `${docBaseUrl}/doc?token=${encodeURIComponent(token)}&v=${encodeURIComponent(String(ver))}`
    try {
      const response = await fetcher(url, { cache: 'no-store' })
      if (seq !== fetchSeq) return
      if (!response || !response.ok) {
        const status = response ? response.status : 'unknown'
        notifyDocError(`Failed to load presentation bytes (HTTP ${status}).`)
        return
      }
      const bytes = await response.arrayBuffer()
      if (seq !== fetchSeq) return
      emitDoc({
        version: ver,
        content: { kind: 'bytes', bytes }
      })
    } catch (error) {
      if (seq !== fetchSeq) return
      notifyDocError(error?.message || 'Failed to fetch presentation document.')
    }
  }

  function request(name, input = {}, { timeoutMs = 30000 } = {}) {
    return new Promise((resolve, reject) => {
      if (!token) {
        reject(new Error('MultiTerminals reviewer session token is invalid'))
        return
      }
      const post = host?.ipc?.postMessage
      if (typeof post !== 'function') {
        reject(new Error('MultiTerminals IPC bridge is unavailable'))
        return
      }
      const id = `req-${++nextRequestId}`
      const effectiveTimeout = Number.isFinite(timeoutMs) && timeoutMs > 0 ? timeoutMs : 30000
      const timer = setTimeout(() => {
        if (!pending.delete(id)) return
        reject(new Error(`Host request timed out: ${name}`))
      }, effectiveTimeout)
      pending.set(id, { resolve, reject, timer })
      try {
        // Keep `token` and `id` as the first two serialized keys: if an oversized
        // payload is refused at the byte cap, the host scans only the leading bytes
        // to reject this exact request id immediately instead of timing out.
        post.call(host.ipc, JSON.stringify({
          token,
          id,
          name: String(name || ''),
          input: input ?? {}
        }))
      } catch (error) {
        clearTimeout(timer)
        pending.delete(id)
        reject(new Error(error?.message || 'Failed to send IPC request'))
      }
    })
  }

  function resolveRequest(id, ok, payload) {
    const entry = pending.get(id)
    if (!entry) return false
    pending.delete(id)
    clearTimeout(entry.timer)
    if (ok) {
      entry.resolve(payload)
    } else {
      const msg =
        typeof payload === 'string'
          ? payload
          : typeof payload?.message === 'string'
            ? payload.message
            : typeof payload?.error === 'string'
              ? payload.error
              : 'Host request failed'
      entry.reject(new Error(msg))
    }
    return true
  }

  function onDidChange(listener) {
    if (typeof listener !== 'function') return () => {}
    docListeners.add(listener)
    if (lastDoc) {
      listener(lastDoc)
    } else if (!initialFetchStarted) {
      initialFetchStarted = true
      void fetchDocument(currentVersion)
    }
    return () => {
      docListeners.delete(listener)
    }
  }

  function notifyDocumentChanged(version) {
    const ver = Number(version)
    if (!Number.isSafeInteger(ver) || ver <= 0) return
    currentVersion = ver
    initialFetchStarted = true
    void fetchDocument(ver)
  }

  function applyTheme(vars, scheme) {
    const root = host?.document?.documentElement
    if (!root || !root.style) return
    root.style.colorScheme = scheme === 'light' ? 'light' : 'dark'
    if (vars && typeof vars === 'object') {
      for (const [key, value] of Object.entries(vars)) {
        if (ALLOWED_THEME_KEYS.has(key) && typeof value === 'string') {
          root.style.setProperty(key, value)
        }
      }
    }
  }

  function flushSave() {
    try {
      const handler = host.__mtReviewerFlushHandler
      if (typeof handler === 'function') return handler()
    } catch {
      // Best effort on teardown.
    }
    return undefined
  }

  return {
    orca: {
      document: { onDidChange },
      plugin: { request }
    },
    resolveRequest,
    notifyDocumentChanged,
    notifyDocError,
    applyTheme,
    flushSave,
    pendingCount: () => pending.size
  }
}

/**
 * Installs theme/flush hooks unconditionally and installs `host.orca` + IPC hooks
 * whenever an external test harness has not already provided `host.orca`.
 */
export function installMtBridge(host = globalThis) {
  const bridge = createMtBridge(host)
  host.__mtSetTheme = (vars, scheme) => bridge.applyTheme(vars, scheme)
  host.__mtReviewerFlushSave = () => bridge.flushSave()
  host.__mtReviewerDocumentError = (message) => bridge.notifyDocError(message)
  if (!host.orca) {
    host.orca = bridge.orca
    host.__mtReviewerResolve = (id, ok, payload) => bridge.resolveRequest(id, ok, payload)
    host.__mtReviewerDocumentChanged = (version) => bridge.notifyDocumentChanged(version)
  }
  return bridge
}
