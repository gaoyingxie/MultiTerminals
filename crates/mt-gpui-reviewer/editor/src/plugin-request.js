// Calls the handler this plugin's worker registered with `orca.panels.handle`. Orca exposes the
// call as `orca.plugin.request` on newer frames and as `orca.host.call('plugin.request', …)`
// everywhere else; both resolve with the handler's plain-JSON answer.
//
// Orca validates `params.input` as a plain JSON value before the worker runs: a property holding
// `undefined`, `NaN` or `Infinity` — even nested — makes the whole call fail with
// `input: Invalid input`, and structured-cloned postMessage payloads keep those keys. Every input
// is therefore reduced to plain JSON here, so no handler can trip that check by accident.

const DROP = Symbol('drop')

/** A JSON copy of `value`: no `undefined` properties, non-finite numbers become `null`. */
function toPlainJson(value) {
  if (value === null) return null
  if (typeof value === 'string' || typeof value === 'boolean') return value
  if (typeof value === 'number') return Number.isFinite(value) ? value : null
  if (Array.isArray(value)) return value.map((item) => {
    const clean = toPlainJson(item)
    return clean === DROP ? null : clean
  })
  if (typeof value === 'object') {
    // Call toJSON like JSON.stringify does, so a Date becomes its ISO string rather than {}.
    if (typeof value.toJSON === 'function') return toPlainJson(value.toJSON())
    const clean = {}
    for (const [key, item] of Object.entries(value)) {
      const cleaned = toPlainJson(item)
      if (cleaned !== DROP) clean[key] = cleaned
    }
    return clean
  }
  return DROP
}

function messageOf(error) {
  const text = error?.message ?? String(error)
  // A rejected `plugin.request` carries the worker's own error text, sometimes wrapped.
  return text.replace(/^plugin\.request failed:\s*/i, '').trim() || 'Orca worker did not respond'
}

export async function request(name, input = null, { timeoutMs = 30000 } = {}) {
  const orca = globalThis.orca
  const clean = input === undefined || input === null ? {} : toPlainJson(input)
  const params = clean === DROP ? {} : clean
  try {
    if (orca?.plugin?.request) return await orca.plugin.request(name, params, { timeoutMs })
    if (orca?.host?.call) {
      const answer = await orca.host.call('plugin.request', { name, input: params, timeoutMs })
      return answer?.output ?? null
    }
  } catch (error) {
    throw new Error(messageOf(error))
  }
  throw new Error('Orca plugin API is unavailable: could not reach the worker')
}
