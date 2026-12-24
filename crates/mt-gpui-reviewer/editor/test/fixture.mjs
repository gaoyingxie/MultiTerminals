// A synthetic three-slide deck: title text, a hyperlink, a picture, a table, a shape, a chart,
// and a two-shape group (added to slide 1's XML) so group hit testing is exercised for real.
import JSZip from 'jszip'
import PptxGenJS from 'pptxgenjs'

const MAIN_TYPE = 'application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml'

// The slide show, template and macro-enabled formats differ from .pptx only in the content type of
// ppt/presentation.xml (and, when macro-enabled, a VBA part the viewer never reads).
export const MAIN_TYPES = {
  '.pptx': MAIN_TYPE,
  '.ppsx': 'application/vnd.openxmlformats-officedocument.presentationml.slideshow.main+xml',
  '.potx': 'application/vnd.openxmlformats-officedocument.presentationml.template.main+xml',
  '.pptm': 'application/vnd.ms-powerpoint.presentation.macroEnabled.main+xml',
  '.ppsm': 'application/vnd.ms-powerpoint.slideshow.macroEnabled.main+xml',
  '.potm': 'application/vnd.ms-powerpoint.template.macroEnabled.main+xml'
}

/** The same deck saved as another PowerPoint format, such as `.ppsx`. */
export async function asFormat(deck, extension) {
  const zip = await JSZip.loadAsync(deck)
  const types = await zip.file('[Content_Types].xml').async('string')
  if (!types.includes(MAIN_TYPE)) throw new Error('the fixture has no presentation part')
  zip.file('[Content_Types].xml', types.replace(MAIN_TYPE, MAIN_TYPES[extension]))
  return zip.generateAsync({ type: 'nodebuffer' })
}

// An 8×8 red PNG.
export const RED_PNG =
  'iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEUlEQVR4nGO4o6GBFTEMLQkAe3tLAfuiUfAAAAAASUVORK5CYII='

// 1 inch = 914400 EMU; the slide is 10in × 5.625in (16:9).
const IN = 914400
const GROUP_XML = `<p:grpSp><p:nvGrpSpPr><p:cNvPr id="90" name="Group 1"/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="${IN}" y="${Math.round(4.2 * IN)}"/><a:ext cx="${3 * IN}" cy="${Math.round(0.6 * IN)}"/><a:chOff x="0" y="0"/><a:chExt cx="${3 * IN}" cy="${Math.round(0.6 * IN)}"/></a:xfrm></p:grpSpPr><p:sp><p:nvSpPr><p:cNvPr id="91" name="Grouped Box"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="${IN}" cy="${Math.round(0.6 * IN)}"/></a:xfrm><a:prstGeom prst="roundRect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="1F6F7A"/></a:solidFill></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="1600"/><a:t>Grouped label</a:t></a:r></a:p></p:txBody></p:sp><p:sp><p:nvSpPr><p:cNvPr id="92" name="Grouped Caption"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr><p:spPr><a:xfrm><a:off x="${IN}" y="0"/><a:ext cx="${2 * IN}" cy="${Math.round(0.6 * IN)}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="F2C14E"/></a:solidFill></p:spPr><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="1400"/><a:t>Grouped caption</a:t></a:r></a:p></p:txBody></p:sp></p:grpSp>`

/** Puts a two-shape group near the bottom of slide 1, drawn after every shape pptxgenjs wrote. */
async function addGroup(deck) {
  const zip = await JSZip.loadAsync(deck)
  const path = 'ppt/slides/slide1.xml'
  const xml = await zip.file(path).async('string')
  if (!xml.includes('</p:spTree>')) throw new Error('unexpected slide XML: no spTree')
  zip.file(path, xml.replace('</p:spTree>', `${GROUP_XML}</p:spTree>`))
  return zip.generateAsync({ type: 'nodebuffer' })
}

export async function fixture() {
  const pptx = new PptxGenJS()
  pptx.layout = 'LAYOUT_16x9'

  const title = pptx.addSlide()
  title.background = { color: 'FBF5E6' }
  title.addText('Quarterly review', { x: 0.5, y: 1.2, w: 9, h: 1, fontSize: 40, bold: true, color: 'B8461F' })
  title.addText('Visit the docs', { x: 0.5, y: 2.6, w: 9, h: 0.6, fontSize: 18, hyperlink: { url: 'https://example.com/docs' } })
  title.addNotes('Welcome everyone.\nKeep this under two minutes.')
  title.addImage({ data: `image/png;base64,${RED_PNG}`, x: 7.5, y: 3.5, w: 1.5, h: 1.5 })

  const table = pptx.addSlide()
  table.addText('Revenue', { x: 0.5, y: 0.3, w: 9, h: 0.6, fontSize: 28 })
  table.addTable(
    [
      [{ text: 'Region' }, { text: 'Q3' }],
      [{ text: 'North' }, { text: '$128,000' }],
      [{ text: 'South' }, { text: '$96,500' }]
    ],
    { x: 0.5, y: 1.2, w: 6, fontSize: 16, border: { type: 'solid', pt: 1, color: '888888' } }
  )
  table.addShape(pptx.ShapeType.roundRect, { x: 7, y: 1.2, w: 2.5, h: 1.5, fill: { color: '1F6F7A' }, rectRadius: 0.2 })

  const chart = pptx.addSlide()
  chart.addText('Growth', { x: 0.5, y: 0.3, w: 9, h: 0.6, fontSize: 28 })
  chart.addNotes('Growth came from the North region.')
  chart.addChart(pptx.ChartType.bar, [{ name: 'Sales', labels: ['Q1', 'Q2', 'Q3'], values: [40, 65, 90] }], {
    x: 0.5, y: 1.2, w: 8, h: 4
  })

  return addGroup(await pptx.write({ outputType: 'nodebuffer' }))
}

/**
 * Moves the deck's chart from `ppt/charts/` to `dir`, the way producers that write their own OPC
 * parts do (the voxel-streaming deck keeps them in `ppt/slides/charts/`). The slide relationship,
 * the chart's own relationship to the embedded workbook and the content-type override all follow,
 * so PowerPoint opens the result exactly like the original. `slideTarget` gets the chart file name.
 */
async function relocateChart({ dir, slideTarget, workbookTarget }) {
  const zip = await JSZip.loadAsync(await fixture())
  // pptxgenjs numbers chart parts from a process-wide counter, so a test that builds the deck after
  // another one gets `chart2.xml`; take whichever chart this package actually holds.
  const from = Object.keys(zip.files).find((name) => /^ppt\/charts\/[^/]+\.xml$/.test(name))
  if (!from) throw new Error('unexpected fixture: no chart part')
  const file = from.slice(from.lastIndexOf('/') + 1)
  zip.file(`${dir}/${file}`, await zip.file(from).async('string'))
  zip.file(
    `${dir}/_rels/${file}.rels`,
    (await zip.file(`ppt/charts/_rels/${file}.rels`).async('string'))
      .replace('Target="../embeddings/', `Target="${workbookTarget}`)
  )
  zip.remove(from)
  zip.remove(`ppt/charts/_rels/${file}.rels`)

  const types = await zip.file('[Content_Types].xml').async('string')
  zip.file('[Content_Types].xml', types.replace(`/${from}`, `/${dir}/${file}`))

  const relsPath = 'ppt/slides/_rels/slide3.xml.rels'
  const rels = await zip.file(relsPath).async('string')
  if (!rels.includes(`Target="/${from}"`)) throw new Error('unexpected slide rels: no chart relationship')
  zip.file(relsPath, rels.replace(`Target="/${from}"`, `Target="${slideTarget(file)}"`))
  return zip.generateAsync({ type: 'nodebuffer' })
}

/** The base deck with its chart stored outside `ppt/charts/`, as `ppt/slides/charts/chart1.xml`. */
export function chartOutsideChartsDir() {
  return relocateChart({
    dir: 'ppt/slides/charts',
    slideTarget: (file) => `/ppt/slides/charts/${file}`,
    workbookTarget: '../../embeddings/'
  })
}

/** The same relocation to `ppt/media/charts/`, reached through a `../` relative slide target. */
export function chartBehindDotDot() {
  return relocateChart({
    dir: 'ppt/media/charts',
    slideTarget: (file) => `../media/charts/${file}`,
    workbookTarget: '../../embeddings/'
  })
}

// A minimal SmartArt drawing part: one teal box with a label, in the `dsp` namespace PowerPoint
// writes SmartArt drawings in. It is enough for the viewer's diagram path (which reads the part's
// `spTree` and draws its shapes) without pulling in a real diagram layout engine.
const DIAGRAM_DRAWING = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<dsp:drawing xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><dsp:spTree><dsp:nvGrpSpPr><dsp:cNvPr id="0" name=""/><dsp:cNvGrpSpPr/><dsp:nvPr/></dsp:nvGrpSpPr><dsp:grpSpPr/><dsp:sp><dsp:nvSpPr><dsp:cNvPr id="1" name="SmartArt box"/><dsp:cNvSpPr/><dsp:nvPr/></dsp:nvSpPr><dsp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="2743200" cy="914400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:solidFill><a:srgbClr val="1F6F7A"/></a:solidFill></dsp:spPr><dsp:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="en-US" sz="1600"/><a:t>SmartArt box</a:t></a:r></a:p></dsp:txBody></dsp:sp></dsp:spTree></dsp:drawing>`

// A SmartArt graphic frame pointing at its five diagram parts, the way PowerPoint writes one.
const DIAGRAM_FRAME = `<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="77" name="SmartArt"/><p:cNvGraphicFramePr/><p:nvPr/></p:nvGraphicFramePr><p:xfrm><a:off x="914400" y="2743200"/><a:ext cx="2743200" cy="914400"/></p:xfrm><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/diagram"><dgm:relIds xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" r:dm="rId20" r:lo="rId21" r:qs="rId22" r:cs="rId23" r:drawing="rId24"/></a:graphicData></a:graphic></p:graphicFrame>`

/**
 * The base deck with a SmartArt graphic frame on slide 3 whose drawing and layout parts sit outside
 * `ppt/diagrams/` (`ppt/slides/diagrams/`), plus a data, quick-style and color part elsewhere. The
 * relationship types and the content-type overrides are the ones PowerPoint uses.
 */
export async function smartArtDeck() {
  const zip = await JSZip.loadAsync(await fixture())
  const diagramRoot = 'http://schemas.openxmlformats.org/officeDocument/2006/relationships'
  zip.file('ppt/slides/diagrams/drawing1.xml', DIAGRAM_DRAWING)
  zip.file('ppt/slides/diagrams/layout1.xml', '<?xml version="1.0" encoding="UTF-8" standalone="yes"?><dgm:layoutDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram" uniqueId="{00000000-0000-0000-0000-000000000001}"/>')
  zip.file('ppt/slides/diagrams/quickStyle1.xml', '<?xml version="1.0" encoding="UTF-8" standalone="yes"?><dgm:styleDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram"/>')
  zip.file('ppt/slides/diagrams/colors1.xml', '<?xml version="1.0" encoding="UTF-8" standalone="yes"?><dgm:colorsDef xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram"/>')
  zip.file('ppt/media/diagramData1.xml', '<?xml version="1.0" encoding="UTF-8" standalone="yes"?><dgm:dataModel xmlns:dgm="http://schemas.openxmlformats.org/drawingml/2006/diagram"/>')

  const relsPath = 'ppt/slides/_rels/slide3.xml.rels'
  const rels = await zip.file(relsPath).async('string')
  const additions = [
    ['rId20', 'diagramData', '../media/diagramData1.xml'],
    ['rId21', 'diagramLayout', 'diagrams/layout1.xml'],
    ['rId22', 'diagramQuickStyle', 'diagrams/quickStyle1.xml'],
    ['rId23', 'diagramColors', 'diagrams/colors1.xml'],
    ['rId24', 'diagramDrawing', 'diagrams/drawing1.xml']
  ].map(([id, type, target]) => `<Relationship Id="${id}" Type="${diagramRoot}/${type}" Target="${target}"/>`)
  zip.file(relsPath, rels.replace('</Relationships>', `${additions.join('')}</Relationships>`))

  const slidePath = 'ppt/slides/slide3.xml'
  const slide = await zip.file(slidePath).async('string')
  if (!slide.includes('</p:spTree>')) throw new Error('unexpected slide XML: no spTree')
  zip.file(slidePath, slide.replace('</p:spTree>', `${DIAGRAM_FRAME}</p:spTree>`))

  const types = await zip.file('[Content_Types].xml').async('string')
  zip.file(
    '[Content_Types].xml',
    types.replace('</Types>', [
      ['/ppt/slides/diagrams/drawing1.xml', 'application/vnd.openxmlformats-officedocument.drawingml.diagramDrawing+xml'],
      ['/ppt/slides/diagrams/layout1.xml', 'application/vnd.openxmlformats-officedocument.drawingml.diagramLayout+xml'],
      ['/ppt/slides/diagrams/quickStyle1.xml', 'application/vnd.openxmlformats-officedocument.drawingml.diagramStyle+xml'],
      ['/ppt/slides/diagrams/colors1.xml', 'application/vnd.openxmlformats-officedocument.drawingml.diagramColors+xml'],
      ['/ppt/media/diagramData1.xml', 'application/vnd.openxmlformats-officedocument.drawingml.diagramData+xml']
    ].map(([name, type]) => `<Override PartName="${name}" ContentType="${type}"/>`).join('') + '</Types>')
  )
  return zip.generateAsync({ type: 'nodebuffer' })
}

/**
 * The base deck with its slide master's theme stored outside `ppt/theme/`, at
 * `ppt/slideMasters/theme/theme2.xml`, as some producers write it. The layout keeps its `bg1`
 * background reference, so the inherited slide background and every theme color depend on the
 * master-to-theme relationship being followed. `lt1` is the theme's light color, which is what `bg1`
 * maps to through the master's color map.
 */
export async function masterThemeDeck({ lt1 = 'FFFFFF' } = {}) {
  const zip = await JSZip.loadAsync(await fixture())
  const theme = (await zip.file('ppt/theme/theme1.xml').async('string'))
    .replace(/<a:lt1>.*?<\/a:lt1>/s, `<a:lt1><a:srgbClr val="${lt1}"/></a:lt1>`)
  zip.file('ppt/slideMasters/theme/theme2.xml', theme)
  const types = await zip.file('[Content_Types].xml').async('string')
  zip.file(
    '[Content_Types].xml',
    types.replace(
      '</Types>',
      '<Override PartName="/ppt/slideMasters/theme/theme2.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/></Types>'
    )
  )
  const relsPath = 'ppt/slideMasters/_rels/slideMaster1.xml.rels'
  const rels = await zip.file(relsPath).async('string')
  zip.file(relsPath, rels.replace(/Target="\.\.\/theme\/theme1\.xml"/, 'Target="/ppt/slideMasters/theme/theme2.xml"'))
  return zip.generateAsync({ type: 'nodebuffer' })
}