// OPC relationship helpers shared by the compatibility shims that add parts the renderer's package
// reader does not collect on its own (see theme-parts.js and graphic-parts.js).
//
// `resolveTarget` mirrors the renderer's own resolver exactly (`Kt` in the bundled reader): strip a
// query/fragment suffix, treat a leading `/` as package-absolute, resolve `.`/`..` against the
// owning part's directory, and percent-decode every target segment. Registering a part under a path
// the renderer would compute differently is the same as not registering it at all.

const EXTERNAL = /^external$/i

/** Decodes the XML entities a `.rels` attribute value may carry. */
function decodeEntities(value) {
  return value
    .replace(/&(?:amp|#38);/g, '&')
    .replace(/&(?:lt|#60);/g, '<')
    .replace(/&(?:gt|#62);/g, '>')
    .replace(/&(?:quot|#34);/g, '"')
    .replace(/&(?:apos|#39);/g, "'")
}

/** Relationship entries of a `.rels` part: `{ type, target, external }`. */
export function relationships(xml) {
  const out = []
  if (typeof xml !== 'string') return out
  for (const tag of xml.match(/<Relationship\b[^>]*>/g) ?? []) {
    const attributes = {}
    for (const [, name, value] of tag.matchAll(/([\w:.-]+)\s*=\s*"([^"]*)"/g)) attributes[name] = value
    const target = decodeEntities(attributes.Target ?? '')
    if (!target) continue
    out.push({
      type: attributes.Type ?? '',
      target,
      external: EXTERNAL.test(attributes.TargetMode ?? '')
    })
  }
  return out
}

/** Splits a path into its non-empty segments, keeping each one as written. */
function segments(path) {
  return String(path).replace(/\\/g, '/').split('/').filter(Boolean)
}

/** Splits a relationship target into segments, percent-decoding each one like the renderer does. */
function decodedSegments(path) {
  return segments(path).map((part) => {
    try {
      return decodeURIComponent(part)
    } catch {
      return part
    }
  })
}

/**
 * Resolves a relationship target against the part that owns the `.rels` file, as OPC does — and with
 * the renderer's exact result, so the package paths we register are the ones it later looks up.
 * `base` is that part's package path (`ppt/slides/slide4.xml`), not its directory.
 */
export function resolveTarget(base, target) {
  const clean = String(target).split(/[?#]/)[0]
  if (clean.startsWith('/')) return decodedSegments(clean).join('/')
  const parts = segments(base).slice(0, -1)
  for (const part of decodedSegments(clean)) {
    if (part === '..') parts.pop()
    else if (part !== '.') parts.push(part)
  }
  return parts.join('/')
}

/** The part path a `.rels` path belongs to: `ppt/slides/_rels/slide1.xml.rels` → `ppt/slides/slide1.xml`. */
export function sourceOf(relsPath) {
  return relsPath.replace(/\/_rels\/([^/]+)\.rels$/, '/$1')
}

/** The `.rels` path that describes a part: `ppt/charts/chart1.xml` → `ppt/charts/_rels/chart1.xml.rels`. */
export function relsPathOf(partPath) {
  const at = partPath.lastIndexOf('/')
  return at < 0 ? `_rels/${partPath}.rels` : `${partPath.slice(0, at)}/_rels/${partPath.slice(at + 1)}.rels`
}

/** `[source part path, rels XML]` for every part whose relationships the renderer collected. */
export function relationshipParts(files) {
  const out = []
  if (typeof files?.presentationRels === 'string') out.push(['ppt/presentation.xml', files.presentationRels])
  for (const rels of [files?.slideRels, files?.slideLayoutRels, files?.slideMasterRels]) {
    for (const [relsPath, xml] of rels ?? []) {
      const source = sourceOf(relsPath)
      if (source !== relsPath) out.push([source, xml])
    }
  }
  return out
}
