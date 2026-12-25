// Bounded ZIP entry inflation shared by `theme-parts.js` and `notes.js`.
//
// Never trust the central directory's declared `uncompressedSize` alone: a hostile
// producer can declare a few bytes while the deflate stream expands into hundreds of
// megabytes. This helper checks the declared size first (cheap early reject) and then
// streams decompressed bytes in small chunks, aborting the upstream JSZip worker chain
// the moment actual produced bytes exceed `cap` — before concatenating or decoding.

/**
 * Inflate one ZIP entry with hard byte bounds.
 *
 * @param {object} entry JSZip entry object (must support `internalStream`).
 * @param {{ maxEntryBytes: number, remainingBytes?: number }} budget
 * @returns {Promise<{ ok: true, text: string, bytes: number } | { ok: false, oversize: boolean }>}
 */
export async function readZipEntryCapped(entry, { maxEntryBytes, remainingBytes = Infinity }) {
  if (!entry || entry.dir || typeof entry.internalStream !== 'function') {
    return { ok: false, oversize: false }
  }
  const cap = Math.min(maxEntryBytes, remainingBytes)
  if (!Number.isFinite(cap) || cap <= 0) {
    return { ok: false, oversize: true }
  }
  // Fast pre-check on declared size (kept as a front gate, never the only defense).
  const declared = entry._data?.uncompressedSize
  if (Number.isFinite(declared) && declared > cap) {
    return { ok: false, oversize: true }
  }

  return new Promise((resolve) => {
    let settled = false
    let totalBytes = 0
    let chunks = []

    const finish = (result) => {
      if (settled) return
      settled = true
      chunks = []
      resolve(result)
    }

    let stream
    try {
      stream = entry.internalStream('uint8array')
    } catch {
      finish({ ok: false, oversize: false })
      return
    }

    stream.on('data', (chunk) => {
      if (settled) return
      const len = chunk && typeof chunk.length === 'number' ? chunk.length : 0
      if (totalBytes + len > cap) {
        // Stop inflating immediately: release accumulated chunks and synchronously
        // pause the upstream DataWorker chain (keeps JSZip listener arrays intact).
        finish({ ok: false, oversize: true })
        try {
          stream.pause()
        } catch {
          // Stream already ended; ignore.
        }
        return
      }
      totalBytes += len
      chunks.push(chunk)
    })

    stream.on('error', () => finish({ ok: false, oversize: false }))

    stream.on('end', () => {
      if (settled) return
      if (totalBytes > cap) {
        finish({ ok: false, oversize: true })
        return
      }
      try {
        const merged = new Uint8Array(totalBytes)
        let offset = 0
        for (const part of chunks) {
          merged.set(part, offset)
          offset += part.length
        }
        const text = new TextDecoder('utf-8', { fatal: false }).decode(merged)
        finish({ ok: true, text, bytes: totalBytes })
      } catch {
        finish({ ok: false, oversize: false })
      }
    })

    try {
      stream.resume()
    } catch {
      finish({ ok: false, oversize: false })
    }
  })
}
