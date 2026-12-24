// Theme parts outside `ppt/theme/`. The renderer's package reader only collects themes stored
// directly under `ppt/theme/`, but a slide master may point at a theme anywhere in the package (this
// deck keeps it at `ppt/slideMasters/theme/theme2.xml`). The master is still parsed and its `clrMap`
// is kept, so a background that inherits `bg1` maps to `lt1` — but with the theme missing from the
// package the color scheme is empty and every `schemeClr` resolves to `#000000`, painting the slide
// black (and dark text on it nearly invisible). Read every theme a master (or the presentation)
// links to and register it in the package's theme map before the presentation is built.
import JSZip from 'jszip'
import { relationships, relationshipParts, resolveTarget } from './rels.js'

const THEME_REL = /\/theme$/
const MAX_THEME_BYTES = 2 * 1024 * 1024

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
  await Promise.all(missing.map(async (path) => {
    const entry = entries.get(path)
    if (!entry) return
    // JSZip keeps the declared size from the central directory; refuse oversized parts before inflating.
    if ((entry._data?.uncompressedSize ?? 0) > MAX_THEME_BYTES) return
    const xml = await entry.async('string')
    if (xml.length > MAX_THEME_BYTES || !/<a:theme[\s>]/.test(xml)) return
    files.themes.set(path, xml)
  }))
}
