// Speaker notes. The renderer does not parse notes slides, so the notes part a slide links to is read
// from the package on demand, with its own ZIP reader opened once per file version.
import JSZip from 'jszip'
import { readZipEntryCapped } from './zip-limits.js'

const P = 'http://schemas.openxmlformats.org/presentationml/2006/main'
const A = 'http://schemas.openxmlformats.org/drawingml/2006/main'
const NOTES_REL = /\/notesSlide$/
export const MAX_NOTES_BYTES = 4 * 1024 * 1024
// Aggregate budget per presentation version (`bytes` buffer): bounds cumulative
// notes inflation even across a deck with thousands of slides or hostile notes parts.
export const MAX_TOTAL_NOTES_BYTES = 16 * 1024 * 1024

/** The package path of the notes part linked from a slide, or null when it has none. */
export function notesPathFor(slide) {
  if (!slide?.rels || !slide.slidePath) return null
  for (const rel of slide.rels.values()) {
    if (!NOTES_REL.test(rel.type) || /^external$/i.test(rel.targetMode ?? '')) continue
    return resolve(slide.slidePath, rel.target)
  }
  return null
}

function resolve(base, target) {
  const parts = target.startsWith('/') ? [] : base.split('/').slice(0, -1)
  for (const part of target.replace(/^\//, '').split('/')) {
    if (part === '..') parts.pop()
    else if (part && part !== '.') parts.push(part)
  }
  return parts.join('/')
}

const zips = new WeakMap()
function zipOf(bytes) {
  let record = zips.get(bytes)
  if (!record) {
    record = {
      zip: JSZip.loadAsync(bytes),
      totalBytes: 0,
      results: new Map()
    }
    zips.set(bytes, record)
  }
  return record
}

/** The text of the notes body placeholder, one line per paragraph; '' when the slide has none. */
export async function readNotes(bytes, slide) {
  const path = notesPathFor(slide)
  if (!bytes || !path) return ''
  const record = zipOf(bytes)
  // Re-reading a slide's notes reuses its settled result without consuming budget twice.
  if (record.results.has(path)) return record.results.get(path)
  if (record.totalBytes >= MAX_TOTAL_NOTES_BYTES) return null

  const task = (async () => {
    try {
      const entry = (await record.zip).file(path)
      if (!entry) return ''
      const remaining = MAX_TOTAL_NOTES_BYTES - record.totalBytes
      const result = await readZipEntryCapped(entry, {
        maxEntryBytes: MAX_NOTES_BYTES,
        remainingBytes: remaining
      })
      if (!result.ok) {
        // Once the aggregate ceiling has been exhausted by an oversized entry,
        // refuse to inflate further notes parts for this presentation version.
        if (result.oversize) {
          record.totalBytes = Math.max(record.totalBytes + MAX_NOTES_BYTES, MAX_TOTAL_NOTES_BYTES)
        }
        return null
      }
      if (result.bytes > MAX_NOTES_BYTES) return null
      record.totalBytes += result.bytes
      return notesText(result.text)
    } catch {
      return null
    }
  })()
  record.results.set(path, task)
  return task
}

export function notesText(xml) {
  const doc = new DOMParser().parseFromString(xml, 'application/xml')
  if (doc.getElementsByTagName('parsererror').length) return null
  const bodies = [...doc.getElementsByTagNameNS(P, 'sp')].filter((shape) => {
    const ph = shape.getElementsByTagNameNS(P, 'ph')[0]
    return ph && ph.getAttribute('type') === 'body'
  })
  const lines = []
  for (const body of bodies) {
    for (const paragraph of body.getElementsByTagNameNS(A, 'p')) {
      let line = ''
      for (const node of paragraph.getElementsByTagNameNS('*', '*')) {
        if (node.namespaceURI !== A) continue
        if (node.localName === 't') line += node.textContent
        else if (node.localName === 'br') line += '\n'
      }
      lines.push(line)
    }
  }
  return lines.join('\n').replace(/\n{3,}/g, '\n\n').trim()
}
