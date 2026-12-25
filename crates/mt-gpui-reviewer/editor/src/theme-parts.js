// Theme parts outside `ppt/theme/`. The renderer's package reader only collects themes stored
// directly under `ppt/theme/`, but a slide master may point at a theme anywhere in the package (this
// deck keeps it at `ppt/slideMasters/theme/theme2.xml`). The master is still parsed and its `clrMap`
// is kept, so a background that inherits `bg1` maps to `lt1` — but with the theme missing from the
// package the color scheme is empty and every `schemeClr` resolves to `#000000`, painting the slide
// black (and dark text on it nearly invisible). Read every theme a master (or the presentation)
// links to and register it in the package's theme map before the presentation is built.
import JSZip from 'jszip'
import { relationships, relationshipParts, resolveTarget } from './rels.js'
import { readZipEntryCapped } from './zip-limits.js'

const THEME_REL = /\/theme$/
export const MAX_THEME_BYTES = 2 * 1024 * 1024
// Aggregate cap across every theme we inflate for one package; themes are kept in
// memory next to the package so their total needs its own ceiling (mirrors graphic-parts).
export const MAX_TOTAL_THEME_BYTES = 8 * 1024 * 1024

/** Package paths of the themes the presentation and its masters link to. */
export function themePartPaths(files) {
  const paths = new Set()
  for (const [source, xml] of relationshipParts(files)) {
    for (const rel of relationships(xml)) {
      if (!THEME_REL.test(rel.type) || rel.external) continue
      paths.add(resolveTarget(source, rel.target))
    }
  }
  return paths
}

/**
 * Adds theme parts the renderer's reader skipped to `files.themes`, keyed by package path, so the
 * relationship chain from a master to its theme resolves. Only reads parts whose path is missing.
 */
export async function registerThemeParts(bytes, files) {
  if (!bytes || !files?.themes) return
  const missing = [...themePartPaths(files)].filter((path) => !files.themes.has(path))
  if (missing.length === 0) return
  const zip = await JSZip.loadAsync(bytes)
  const entries = new Map()
  for (const [name, entry] of Object.entries(zip.files)) {
    if (!entry.dir) entries.set(name.replace(/\\/g, '/'), entry)
  }

  // Serial loop with an aggregate budget: once total produced bytes exceed
  // MAX_TOTAL_THEME_BYTES we stop BEFORE touching (inflating) any remaining entry.
  let totalBytes = 0
  for (const path of missing) {
    if (totalBytes >= MAX_TOTAL_THEME_BYTES) break
    const entry = entries.get(path)
    if (!entry) continue
    const result = await readZipEntryCapped(entry, {
      maxEntryBytes: MAX_THEME_BYTES,
      remainingBytes: MAX_TOTAL_THEME_BYTES - totalBytes
    })
    if (!result.ok) {
      if (result.oversize) break
      continue
    }
    // Post-inflate check on actual UTF-8 byte length, never just declared size.
    if (result.bytes > MAX_THEME_BYTES || totalBytes + result.bytes > MAX_TOTAL_THEME_BYTES) {
      break
    }
    if (!/<a:theme[\s>]/.test(result.text)) continue
    files.themes.set(path, result.text)
    totalBytes += result.bytes
  }
}
