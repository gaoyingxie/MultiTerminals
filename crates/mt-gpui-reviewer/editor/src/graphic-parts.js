// Graphic parts outside the folders the renderer's package reader scans.
//
// The reader collects a chart only from `ppt/charts/`, its relationships only from
// `ppt/charts/_rels/`, and SmartArt parts only from `ppt/diagrams/`. A producer that files them
// anywhere else — this deck keeps four charts in `ppt/slides/charts/` — leaves the slide's
// graphic frame with a `chartPath` pointing at a part the built presentation has never seen, so the
// renderer paints its dashed "Chart not found" placeholder even though PowerPoint shows the chart.
// The chart's own related parts (chart style, chart color style, theme override) and SmartArt
// drawings have the same weakness, since they are looked up by the same package path.
//
// Read every such part the slides, layouts and masters link to, plus the parts those link to, and
// register them in the package before the presentation is built. Parts the reader already collected
// are left untouched.
//
// Modern charts (`chartEx` parts, e.g. funnel or treemap) are deliberately not collected: the
// renderer has no parser for them at all, so registering the part would only replace the placeholder
// with a parse failure. They are left to the renderer's own "Chart not found" fallback.
import JSZip from 'jszip'
import { relationships, relationshipParts, relsPathOf, resolveTarget } from './rels.js'

// A chart part is XML generated from the chart's data; anything past a few MiB is out of scope for
// a preview, and refusing it before inflating keeps a hostile package from costing a lot of memory.
const MAX_PART_BYTES = 4 * 1024 * 1024
const MAX_PARTS = 256
// Every part added here is read and kept in memory next to the package, so the sum needs a ceiling
// of its own — the renderer's own limits only cover the parts its reader collected.
const MAX_TOTAL_BYTES = 32 * 1024 * 1024

// Content guards: a part is only registered in a map whose parser will read it if it looks like that
// kind of part. Namespace prefixes vary by producer, so only the local name is matched.
const CHART_SPACE = /<(?:[A-Za-z_][\w.-]*:)?chartSpace[\s>]/
const THEME = /<(?:[A-Za-z_][\w.-]*:)?theme[\s>]/

/** Each kind we can register: how to recognise its relationship, its map, and its content guard. */
const KINDS = [
  { type: /\/chart$/, map: 'charts', guard: CHART_SPACE },
  { type: /\/chartStyle$/, map: 'chartStyles', guard: null },
  { type: /\/chartColorStyle$/, map: 'chartColors', guard: null },
  { type: /\/themeOverride$/, map: 'themeOverrides', guard: THEME },
  { type: /\/(?:diagramDrawing|diagramLayout|diagramData|diagramColors|diagramQuickStyle)$/, map: 'diagramDrawings', guard: null }
]

const kindOf = (type) => KINDS.find((kind) => kind.type.test(type))

/** Package paths, with the map each belongs in, of the graphic parts the deck links to. */
export function graphicPartPaths(files) {
  const wanted = new Map()
  for (const [source, xml] of relationshipParts(files)) {
    for (const rel of relationships(xml)) {
      if (rel.external) continue
      const kind = kindOf(rel.type)
      if (kind) wanted.set(resolveTarget(source, rel.target), kind)
    }
  }
  return wanted
}

/** The `.rels` path of every chart the package holds, whether the reader found it or we added it. */
function chartRelsPaths(files) {
  return [...(files?.charts?.keys() ?? [])].map((path) => [path, relsPathOf(path)])
}

/**
 * Adds the graphic parts the renderer skipped to `files`, keyed by package path. Only reads parts
 * that are missing, so a deck the reader fully understood costs no ZIP inflation here.
 */
export async function registerGraphicParts(bytes, files) {
  if (!bytes || !files?.charts) return
  const wanted = [...graphicPartPaths(files)].filter(([path, kind]) => files[kind.map] && !files[kind.map].has(path))
  const relsMissing = chartRelsPaths(files).filter(([, relsPath]) => files.chartRels && !files.chartRels.has(relsPath))
  if (wanted.length === 0 && relsMissing.length === 0) return

  const zip = await JSZip.loadAsync(bytes)
  const entries = new Map()
  for (const [name, entry] of Object.entries(zip.files)) {
    if (!entry.dir) entries.set(name.replace(/\\/g, '/'), entry)
  }

  // JSZip keeps the declared size from the central directory; refuse oversized parts before inflating.
  const read = async (path, guard) => {
    const entry = entries.get(path)
    if (!entry) return undefined
    if ((entry._data?.uncompressedSize ?? 0) > MAX_PART_BYTES) return undefined
    const xml = await entry.async('string')
    if (xml.length > MAX_PART_BYTES) return undefined
    if (guard && !guard.test(xml)) return undefined
    return xml
  }

  const added = new Set()
  let total = 0
  const add = async (path, kind) => {
    const map = files[kind.map]
    if (!map || map.has(path) || added.size >= MAX_PARTS || total >= MAX_TOTAL_BYTES) return false
    const xml = await read(path, kind.guard)
    if (xml === undefined || total + xml.length > MAX_TOTAL_BYTES) return false
    total += xml.length
    map.set(path, xml)
    added.add(path)
    return true
  }

  // 1. The parts the deck's drawing parts point at, wherever the producer filed them.
  for (const [path, kind] of wanted) await add(path, kind)

  // 2. A chart lists its style, color style and theme override in its own `.rels`; the reader only
  //    collects those from `ppt/charts/`, and they are resolved against the chart part, not the slide.
  for (const [chartPath] of chartRelsPaths(files)) {
    const relsPath = relsPathOf(chartPath)
    if (!files.chartRels || files.chartRels.has(relsPath)) continue
    const xml = await read(relsPath, null)
    if (xml === undefined) continue
    files.chartRels.set(relsPath, xml)
    for (const rel of relationships(xml)) {
      if (rel.external) continue
      const kind = kindOf(rel.type)
      if (kind && kind.map !== 'charts') await add(resolveTarget(chartPath, rel.target), kind)
    }
  }

  // 3. SmartArt parts link to each other (data → layout, quick style and colors), so follow the ones
  //    we added until every part of each diagram is known. The renderer reads drawings and layouts
  //    from this map by path and never reads a diagram's own `.rels`, so those are not registered.
  const queue = [...added].filter((path) => files.diagramDrawings?.has(path))
  while (queue.length > 0 && added.size < MAX_PARTS) {
    const partPath = queue.pop()
    const xml = await read(relsPathOf(partPath), null)
    if (xml === undefined) continue
    for (const rel of relationships(xml)) {
      if (rel.external) continue
      const kind = kindOf(rel.type)
      if (!kind || kind.map !== 'diagramDrawings') continue
      const target = resolveTarget(partPath, rel.target)
      if (await add(target, kind)) queue.push(target)
    }
  }
}
