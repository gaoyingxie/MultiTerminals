// Graphic parts stored outside the folders the renderer's package reader scans. A producer that
// files a chart under, say, `ppt/slides/charts/` leaves the slide's graphic frame pointing at a part
// the built presentation never received, and the renderer draws "Chart not found" instead of it.
// These tests cover the path resolution (it must agree with the renderer's own resolver) and the
// registration of the parts the reader skipped.
import assert from 'node:assert/strict'
import test from 'node:test'
import JSZip from 'jszip'
import { graphicPartPaths, registerGraphicParts } from '../src/graphic-parts.js'
import { relationships, resolveTarget } from '../src/rels.js'

const REL = {
  chart: 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart',
  chartStyle: 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartStyle',
  themeOverride: 'http://schemas.microsoft.com/office/2011/relationships/themeOverride',
  slide: 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide'
}

const rels = (entries) =>
  `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">${
    entries
      .map(([id, type, target, mode]) => `<Relationship Id="${id}" Type="${type}" Target="${target}"${mode ? ` TargetMode="${mode}"` : ''}/>`)
      .join('')
  }</Relationships>`

// A `files` object shaped like the renderer's package reader output, with only what these tests need.
function packageFiles({ slideRels = [], layoutRels = [], masterRels = [], charts = [] } = {}) {
  return {
    presentationRels: rels([['rId1', REL.slide, 'slides/slide1.xml']]),
    slideRels: new Map(slideRels),
    slideLayoutRels: new Map(layoutRels),
    slideMasterRels: new Map(masterRels),
    charts: new Map(charts.map(([path, xml]) => [path, xml])),
    chartRels: new Map(),
    chartStyles: new Map(),
    chartColors: new Map(),
    chartThemes: new Map(),
    themeOverrides: new Map(),
    diagramDrawings: new Map()
  }
}

const CHART_XML = '<?xml version="1.0"?><c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"/>'

test('resolves relationship targets the way the renderer does', () => {
  const base = 'ppt/slides/slide4.xml'
  assert.equal(resolveTarget(base, '/ppt/slides/charts/chart1.xml'), 'ppt/slides/charts/chart1.xml')
  assert.equal(resolveTarget(base, '../charts/chart1.xml'), 'ppt/charts/chart1.xml')
  assert.equal(resolveTarget(base, 'charts/chart1.xml'), 'ppt/slides/charts/chart1.xml')
  assert.equal(resolveTarget(base, './charts/./chart1.xml'), 'ppt/slides/charts/chart1.xml')
  assert.equal(resolveTarget(base, '../media/chart 1.xml'), 'ppt/media/chart 1.xml')
  assert.equal(resolveTarget(base, '../media/chart%201.xml'), 'ppt/media/chart 1.xml')
  assert.equal(resolveTarget(base, '../media/chart%201.xml?rev=2'), 'ppt/media/chart 1.xml')
  assert.equal(resolveTarget(base, '../../media/chart1.xml'), 'media/chart1.xml')
  assert.equal(resolveTarget('ppt/charts/chart1.xml', '../embeddings/data.xlsx'), 'ppt/embeddings/data.xlsx')
})

test('reads relationships and skips external ones', () => {
  const parsed = relationships(rels([
    ['rId1', REL.chart, '/ppt/slides/charts/chart1.xml'],
    ['rId2', REL.chart, 'https://example.com/chart.xml', 'External']
  ]))
  assert.deepEqual(parsed.map((rel) => [rel.target, rel.external]), [
    ['/ppt/slides/charts/chart1.xml', false],
    ['https://example.com/chart.xml', true]
  ])
})

test('finds charts, chart styles, theme overrides and diagrams wherever they are filed', () => {
  const files = packageFiles({
    slideRels: [[
      'ppt/slides/_rels/slide4.xml.rels',
      rels([
        ['rId1', REL.chart, '/ppt/slides/charts/chart1.xml'],
        ['rId2', REL.chartStyle, 'charts/style1.xml'],
        ['rId3', REL.themeOverride, '../theme/themeOverride1.xml'],
        ['rId4', 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/diagramDrawing', '../media/diagrams/drawing1.xml'],
        ['rId5', REL.slide, 'slide6.xml']
      ])
    ]],
    layoutRels: [['ppt/slideLayouts/_rels/slideLayout3.xml.rels', rels([['rId1', REL.chart, '../charts/chart9.xml']])]]
  })
  const wanted = graphicPartPaths(files)
  assert.deepEqual([...wanted.keys()].sort(), [
    'ppt/charts/chart9.xml',
    'ppt/media/diagrams/drawing1.xml',
    'ppt/slides/charts/chart1.xml',
    'ppt/slides/charts/style1.xml',
    'ppt/theme/themeOverride1.xml'
  ])
  assert.equal(wanted.get('ppt/slides/charts/chart1.xml').map, 'charts')
  assert.equal(wanted.get('ppt/media/diagrams/drawing1.xml').map, 'diagramDrawings')
})

test('registers a chart filed outside ppt/charts/ with its rels and style parts', async () => {
  const zip = new JSZip()
  zip.file('[Content_Types].xml', '<Types/>')
  zip.file('ppt/slides/charts/chart1.xml', CHART_XML)
  zip.file('ppt/slides/charts/style1.xml', '<cs:chartStyle xmlns:cs="http://schemas.microsoft.com/office/drawing/2012/chartStyle"/>')
  zip.file('ppt/theme/themeOverride1.xml', '<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"/>')
  zip.file('ppt/slides/charts/_rels/chart1.xml.rels', rels([
    ['rId1', REL.chartStyle, 'style1.xml'],
    ['rId2', REL.themeOverride, '../../theme/themeOverride1.xml'],
    ['rId3', 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/package', '../../embeddings/data.xlsx']
  ]))
  const bytes = await zip.generateAsync({ type: 'nodebuffer' })
  const files = packageFiles({
    slideRels: [['ppt/slides/_rels/slide4.xml.rels', rels([['rId1', REL.chart, '/ppt/slides/charts/chart1.xml']])]]
  })

  await registerGraphicParts(bytes, files)

  assert.equal(files.charts.get('ppt/slides/charts/chart1.xml'), CHART_XML)
  assert.match(files.chartRels.get('ppt/slides/charts/_rels/chart1.xml.rels'), /style1\.xml/)
  assert.match(files.chartStyles.get('ppt/slides/charts/style1.xml'), /chartStyle/)
  assert.match(files.themeOverrides.get('ppt/theme/themeOverride1.xml'), /<a:theme/)
  // The renderer's lookup keys are derived from the part path, so the rels map must use the same one.
  assert.equal([...files.chartRels.keys()][0], 'ppt/slides/charts/_rels/chart1.xml.rels')
})

test('leaves parts the reader already collected untouched and skips missing or hostile ones', async () => {
  const zip = new JSZip()
  zip.file('ppt/slides/charts/chart1.xml', CHART_XML)
  // Not a chart space: the part name says chart, the content does not. PowerPoint would open it; the
  // renderer's chart parser would throw, so the placeholder is the safer outcome.
  zip.file('ppt/slides/charts/chart2.xml', '<?xml version="1.0"?><html/>')
  // chart3.xml is referenced but absent from the package.
  zip.file('ppt/charts/chart5.xml', '<c:chartSpace xmlns:c="urn:c"/>')
  const bytes = await zip.generateAsync({ type: 'nodebuffer' })
  const files = packageFiles({
    slideRels: [['ppt/slides/_rels/slide4.xml.rels', rels([
      ['rId1', REL.chart, '/ppt/slides/charts/chart1.xml'],
      ['rId2', REL.chart, '/ppt/slides/charts/chart2.xml'],
      ['rId3', REL.chart, '/ppt/slides/charts/chart3.xml']
    ])]],
    charts: [['ppt/charts/chart5.xml', '<c:chartSpace xmlns:c="urn:c"/>']]
  })

  await registerGraphicParts(bytes, files)

  assert.equal(files.charts.get('ppt/slides/charts/chart1.xml'), CHART_XML)
  assert.equal(files.charts.has('ppt/slides/charts/chart2.xml'), false)
  assert.equal(files.charts.has('ppt/slides/charts/chart3.xml'), false)
  assert.equal(files.charts.get('ppt/charts/chart5.xml'), '<c:chartSpace xmlns:c="urn:c"/>')
})

test('does nothing for a package whose charts the reader already collected', async () => {
  const files = packageFiles({
    slideRels: [['ppt/slides/_rels/slide4.xml.rels', rels([['rId1', REL.chart, '/ppt/charts/chart1.xml']])]],
    charts: [['ppt/charts/chart1.xml', CHART_XML]]
  })
  files.chartRels.set('ppt/charts/_rels/chart1.xml.rels', rels([]))
  const before = new Map(files.charts)
  // Not a ZIP at all: a needless read would throw here, so reaching the end proves the early exit.
  await registerGraphicParts(new Uint8Array([1, 2, 3, 4]), files)
  assert.deepEqual([...files.charts], [...before])
  assert.equal(files.chartRels.size, 1)
})
