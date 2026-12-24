// Flattens one slide into the list of nodes the review overlay can hit-test.
//
// The renderer keeps each group's children as raw XML (`GroupNodeData.children`), and only
// parses them while drawing, so this module reads those children with the same rules the
// renderer uses: `spPr > xfrm` (or `grpSpPr > xfrm`, or a graphic frame's `xfrm`) gives the
// box in EMU at 96 dpi, and each group maps its child space through childOffset/childExtent.
// Positions are accumulated into slide space so a comment written on a group's child keeps the
// same rectangle at any zoom level.
import { isBackgroundNode } from './hit-test.js'

const EMU_PER_PX = 9525
const PREVIEW_LIMIT = 140
const DRAWABLE = new Set(['sp', 'cxnSp', 'pic', 'grpSp', 'graphicFrame'])
const NAME_HOLDERS = ['nvSpPr', 'nvPicPr', 'nvGrpSpPr', 'nvGraphicFramePr', 'nvCxnSpPr']
const TYPE_LABEL = { shape: 'shape', picture: 'picture', table: 'table', chart: 'chart', group: 'group', unknown: 'unknown' }

const emu = (value) => (Number.isFinite(value) ? value / EMU_PER_PX : 0)

function preview(text) {
  return String(text || '')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, PREVIEW_LIMIT)
}

/** Paragraph text of a parsed TextBody (live model node), one line per paragraph. */
function liveText(textBody) {
  if (!textBody || !Array.isArray(textBody.paragraphs)) return ''
  const lines = textBody.paragraphs.map((paragraph) =>
    (paragraph.runs ?? []).map((run) => run.text ?? '').join('').replace(/\s+/g, ' ').trim()
  )
  return lines.filter(Boolean).join('\n')
}

function paragraphText(txBody) {
  if (!txBody || !txBody.exists()) return ''
  const lines = []
  for (const paragraph of txBody.children('p')) {
    lines.push((paragraph.element?.textContent ?? '').replace(/\s+/g, ' ').trim())
  }
  return lines.filter(Boolean).join('\n')
}

function tableText(graphicData) {
  const table = graphicData.child('tbl')
  if (!table.exists()) return ''
  const parts = []
  for (const row of table.children('tr')) {
    for (const cell of row.children('tc')) {
      const text = paragraphText(cell.child('txBody'))
      if (text) parts.push(text)
    }
  }
  return parts.join(' | ')
}

/** cNvPr of any drawing element kind. */
function nonVisual(xml) {
  let cNvPr = xml.child('cNvPr')
  for (const holder of NAME_HOLDERS) {
    const node = xml.child(holder)
    if (node.exists()) {
      cNvPr = node.child('cNvPr')
      break
    }
  }
  return cNvPr
}

/** The transform element for any drawing element kind, like the renderer's findXfrm. */
function transformOf(xml) {
  for (const holder of ['spPr', 'grpSpPr']) {
    const xfrm = xml.child(holder).child('xfrm')
    if (xfrm.exists()) return xfrm
  }
  return xml.child('xfrm')
}

function readBase(xml) {
  const cNvPr = nonVisual(xml)
  const xfrm = transformOf(xml)
  const off = xfrm.child('off')
  const ext = xfrm.child('ext')
  return {
    id: cNvPr.attr('id') ?? '',
    name: cNvPr.attr('name') ?? '',
    hidden: /^(1|true|t|on)$/i.test(String(cNvPr.attr('hidden') ?? '')),
    position: { x: emu(off.numAttr('x') ?? 0), y: emu(off.numAttr('y') ?? 0) },
    size: { w: emu(ext.numAttr('cx') ?? 0), h: emu(ext.numAttr('cy') ?? 0) }
  }
}

function readGroupSpace(xml) {
  const xfrm = transformOf(xml)
  const chOff = xfrm.child('chOff')
  const chExt = xfrm.child('chExt')
  return {
    x: emu(chOff.numAttr('x') ?? 0),
    y: emu(chOff.numAttr('y') ?? 0),
    w: emu(chExt.numAttr('cx') ?? 0),
    h: emu(chExt.numAttr('cy') ?? 0)
  }
}

/** Maps a group's child coordinate space into its parent's, as the renderer does. */
function groupMapping(groupBounds, childOffset, childExtent) {
  const scaleX = childExtent.w > 0 ? groupBounds.w / childExtent.w : 1
  const scaleY = childExtent.h > 0 ? groupBounds.h / childExtent.h : 1
  return {
    offset: {
      x: groupBounds.x - childOffset.x * scaleX,
      y: groupBounds.y - childOffset.y * scaleY
    },
    scale: { x: scaleX, y: scaleY }
  }
}

function typeOfXml(xml) {
  const localName = xml.localName
  if (localName === 'pic') return 'picture'
  if (localName === 'grpSp') return 'group'
  if (localName === 'graphicFrame') {
    const graphicData = xml.child('graphic').child('graphicData')
    if (graphicData.child('tbl').exists()) return 'table'
    // Charts and SmartArt diagrams are opaque boxes with no text of their own.
    if (graphicData.allChildren().some((child) => ['chart', 'relIds'].includes(child.localName))) return 'chart'
    return 'unknown'
  }
  if (localName === 'sp' || localName === 'cxnSp') return 'shape'
  return null
}

function textOfXml(xml, type) {
  if (type === 'table') return tableText(xml.child('graphic').child('graphicData'))
  if (type === 'shape') return paragraphText(xml.child('txBody'))
  return ''
}

function textOfLiveNode(node) {
  if (node.nodeType === 'table') {
    const parts = []
    for (const row of node.rows ?? []) {
      for (const cell of row.cells ?? []) {
        const text = liveText(cell.textBody)
        if (text) parts.push(text)
      }
    }
    return parts.join(' | ')
  }
  if (node.nodeType === 'shape') return liveText(node.textBody)
  return ''
}

function pushNode(out, { id, name, type, bounds, text, hidden, path }) {
  if (hidden) return
  out.push({
    key: `${type}:${id}:${name}`,
    path,
    id,
    name,
    type: TYPE_LABEL[type] ?? 'unknown',
    bounds: { x: bounds.x, y: bounds.y, w: bounds.w, h: bounds.h },
    textPreview: preview(text),
    hidden: false
  })
}

/** Visits a group child that exists only as raw XML, in its parent group's child space. */
function visitXmlNode(xml, mapping, path, out) {
  const type = typeOfXml(xml)
  if (!type) {
    // A compatibility wrapper can hide a whole shape; follow its first branch.
    if (xml.localName === 'AlternateContent') {
      for (const branch of ['Choice', 'Fallback']) {
        for (const candidate of xml.children(branch)) visitXmlNode(candidate, mapping, path, out)
      }
    }
    return
  }
  const base = readBase(xml)
  const bounds = {
    x: mapping.offset.x + base.position.x * mapping.scale.x,
    y: mapping.offset.y + base.position.y * mapping.scale.y,
    w: base.size.w * mapping.scale.x,
    h: base.size.h * mapping.scale.y
  }
  const here = `${path}/${type}[${base.id || base.name || '? '}]`
  if (type === 'group') {
    const children = xml.allChildren().filter((child) => DRAWABLE.has(child.localName))
    if (children.length === 0) {
      pushNode(out, { ...base, type, bounds, text: '', path: here })
      return
    }
    const space = readGroupSpace(xml)
    const groupMap = groupMapping(bounds, space, space)
    for (const child of children) visitXmlNode(child, groupMap, here, out)
    return
  }
  pushNode(out, { ...base, type, bounds, text: textOfXml(xml, type), path: here })
}

function visitLiveNode(node, mapping, path, out) {
  if (!node || node.hidden) return
  const type = node.nodeType
  const bounds = {
    x: mapping.offset.x + node.position.x * mapping.scale.x,
    y: mapping.offset.y + node.position.y * mapping.scale.y,
    w: node.size.w * mapping.scale.x,
    h: node.size.h * mapping.scale.y
  }
  const here = `${path}/${type}[${node.id || node.name || '?'}]`
  if (type === 'group') {
    const children = node.children ?? []
    if (children.length === 0) {
      pushNode(out, { ...node, type, bounds, text: '', path: here })
      return
    }
    const space = { x: node.childOffset.x, y: node.childOffset.y, w: node.childExtent.w, h: node.childExtent.h }
    const groupMap = groupMapping(bounds, space, space)
    for (const child of children) visitXmlNode(child, groupMap, here, out)
    return
  }
  pushNode(out, {
    id: node.id,
    name: node.name,
    type,
    bounds,
    text: textOfLiveNode(node),
    hidden: node.hidden,
    path: here
  })
}

/**
 * Every hit-testable node of a slide, in draw order, with bounds in intrinsic slide pixels.
 * `slide.nodes` must already be materialized (the caller uses `materializeSlideNodes`).
 */
export function buildSlideIndex(slide, slideWidth, slideHeight) {
  const out = []
  const identity = { offset: { x: 0, y: 0 }, scale: { x: 1, y: 1 } }
  const nodes = slide?.nodes ?? []
  nodes.forEach((node, index) => visitLiveNode(node, identity, String(index), out))
  for (const node of out) node.background = isBackgroundNode(node, slideWidth, slideHeight)
  return out
}

export { TYPE_LABEL }