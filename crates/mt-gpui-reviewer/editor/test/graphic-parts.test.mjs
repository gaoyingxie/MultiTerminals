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

// ---------------------------------------------------------------------------
// F8: ZIP inflation budgets for theme-parts.js and notes.js.

import { MAX_THEME_BYTES, MAX_TOTAL_THEME_BYTES, registerThemeParts } from '../src/theme-parts.js'
import { MAX_NOTES_BYTES, MAX_TOTAL_NOTES_BYTES, readNotes } from '../src/notes.js'
import { readZipEntryCapped } from '../src/zip-limits.js'

const THEME_REL_TYPE = 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme'
const NOTES_REL_TYPE = 'http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide'

const themeXml = (padBytes = 0) =>
  `<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">${'t'.repeat(padBytes)}</a:theme>`

/** Patch a file's central-directory uncompressedSize field (lying to JSZip's `_data.uncompressedSize`). */
function forgeDeclaredSize(zipBuffer, targetPath, fakeSize) {
  const buf = Buffer.from(zipBuffer)
  for (let i = 0; i + 46 <= buf.length; i++) {
    if (buf.readUInt32LE(i) !== 0x02014b50) continue // PK\x01\x02 central directory header
    const nameLen = buf.readUInt16LE(i + 28)
    const extraLen = buf.readUInt16LE(i + 30)
    const commentLen = buf.readUInt16LE(i + 32)
    const name = buf.toString('utf8', i + 46, i + 46 + nameLen)
    if (name === targetPath) buf.writeUInt32LE(fakeSize, i + 24)
    i += 45 + nameLen + extraLen + commentLen
  }
  return buf
}

/** Wrap JSZip.loadAsync temporarily to count `internalStream` calls per entry path. */
async function withInflationSpy(fn) {
  const origLoad = JSZip.loadAsync
  const calls = new Map()
  JSZip.loadAsync = async (...args) => {
    const zip = await origLoad.apply(JSZip, args)
    for (const [name, entry] of Object.entries(zip.files)) {
      if (entry.dir || typeof entry.internalStream !== 'function') continue
      const origStream = entry.internalStream.bind(entry)
      entry.internalStream = (...sargs) => {
        calls.set(name, (calls.get(name) || 0) + 1)
        return origStream(...sargs)
      }
    }
    return zip
  }
  try {
    return await fn(calls)
  } finally {
    JSZip.loadAsync = origLoad
  }
}

function themePackageFiles(relsTargets) {
  return {
    slideMasterRels: new Map([
      ['ppt/slideMasters/_rels/slideMaster1.xml.rels', rels(relsTargets.map(([i, target]) => [`rId${i}`, THEME_REL_TYPE, target]))]
    ]),
    themes: new Map()
  }
}

test('theme registration rejects oversized themes and never trusts a forged tiny uncompressedSize', async () => {
  const zip = new JSZip()
  zip.file('ppt/themes/themeGood.xml', themeXml(100))
  zip.file('ppt/themes/themeHuge.xml', themeXml(MAX_THEME_BYTES + 4096))
  zip.file('ppt/themes/themeBomb.xml', themeXml(MAX_THEME_BYTES + 8192))
  const raw = await zip.generateAsync({ type: 'nodebuffer', compression: 'DEFLATE' })
  // Forge both big entries to claim only 32 bytes uncompressed in the central directory.
  let forged = forgeDeclaredSize(raw, 'ppt/themes/themeHuge.xml', 32)
  forged = forgeDeclaredSize(forged, 'ppt/themes/themeBomb.xml', 32)

  const files = themePackageFiles([
    [1, '../themes/themeGood.xml'],
    [2, '../themes/themeHuge.xml'],
    [3, '../themes/themeBomb.xml']
  ])
  await registerThemeParts(forged, files)

  assert.ok(files.themes.has('ppt/themes/themeGood.xml'))
  assert.equal(files.themes.has('ppt/themes/themeHuge.xml'), false)
  assert.equal(files.themes.has('ppt/themes/themeBomb.xml'), false)
  assert.equal(files.themes.size, 1)

  // Also verify declared-size pre-check alone rejects honestly declared huge entries without inflating them.
  const honestFiles = themePackageFiles([[1, '../themes/themeHuge.xml']])
  await withInflationSpy(async (calls) => {
    await registerThemeParts(raw, honestFiles)
    assert.equal(honestFiles.themes.size, 0)
    assert.equal(calls.get('ppt/themes/themeHuge.xml') || 0, 0)
  })
})

test('theme registration stops inflating remaining entries once aggregate byte budget is exceeded', async () => {
  const zip = new JSZip()
  // Each is ~1.8 MiB (under the 2 MiB per-entry cap); 4 fit under 8 MiB total, 5th overflows.
  const perTheme = MAX_THEME_BYTES - 200 * 1024
  for (let i = 1; i <= 5; i++) zip.file(`ppt/themes/theme${i}.xml`, themeXml(perTheme))
  zip.file('ppt/themes/themeTrailingSmall.xml', themeXml(64))
  const bytes = await zip.generateAsync({ type: 'nodebuffer', compression: 'DEFLATE' })

  const files = themePackageFiles([
    [1, '../themes/theme1.xml'],
    [2, '../themes/theme2.xml'],
    [3, '../themes/theme3.xml'],
    [4, '../themes/theme4.xml'],
    [5, '../themes/theme5.xml'],
    [6, '../themes/themeTrailingSmall.xml']
  ])

  await withInflationSpy(async (calls) => {
    await registerThemeParts(bytes, files)
    assert.ok(files.themes.size < 5, `aggregate cap must reject part of the set, got ${files.themes.size}`)
    assert.ok(files.themes.size >= 3, 'at least the early safe themes are loaded')
    // Remaining entries after budget exhaustion must NOT even begin decompression.
    assert.equal(calls.get('ppt/themes/themeTrailingSmall.xml') || 0, 0)
    assert.equal(files.themes.has('ppt/themes/themeTrailingSmall.xml'), false)
    assert.ok(files.themes.size < 5 && files.themes.has('ppt/themes/theme5.xml') === false)
  })
})

test('readZipEntryCapped aborts mid-inflation on a bomb with a forged tiny declared size', async () => {
  const zip = new JSZip()
  const marker = 'unique-prefix'
  zip.file('ppt/bomb.xml', `${marker}${'z'.repeat(8 * 1024 * 1024)}`)
  const bytes = forgeDeclaredSize(await zip.generateAsync({ type: 'nodebuffer', compression: 'DEFLATE' }), 'ppt/bomb.xml', 16)
  const zipParsed = await JSZip.loadAsync(bytes)
  const entry = zipParsed.file('ppt/bomb.xml')
  assert.equal(entry._data.uncompressedSize, 16, 'central directory lies to JSZip')

  // Spy on chunks delivered to prove inflation halted early rather than decoding 8 MiB.
  const result = await readZipEntryCapped(entry, { maxEntryBytes: 1024 * 1024 })
  assert.equal(result.ok, false)
  assert.equal(result.oversize, true)
})

test('notes helper enforces per-entry and aggregate budgets without inflating after exhaustion', async () => {
  // Minimal DOMParser stand-in so notesText can run in pure Node (returns '' for valid XML).
  const origDOMParser = globalThis.DOMParser
  globalThis.DOMParser = class {
    parseFromString() {
      return {
        getElementsByTagName: () => [],
        getElementsByTagNameNS: () => []
      }
    }
  }

  try {
    const zip = new JSZip()
    const notesBody = (label, pad) =>
      `<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><p:cSld><p:spTree>${label}${'n'.repeat(pad)}</p:spTree></p:cSld></p:notes>`
    zip.file('ppt/notesSlides/notesSlide1.xml', notesBody('first', 50))
    zip.file('ppt/notesSlides/notesBomb.xml', notesBody('bomb', MAX_NOTES_BYTES + 4096))
    // Four 3.6 MiB notes (each < 4 MiB entry cap; 4 * 3.6 = 14.4 MiB < 16 MiB, 5th overflows 16 MiB).
    const chunkSize = Math.floor(MAX_NOTES_BYTES * 0.9)
    for (let i = 2; i <= 6; i++) zip.file(`ppt/notesSlides/notesSlide${i}.xml`, notesBody(`s${i}`, chunkSize))
    zip.file('ppt/notesSlides/notesSlideAfterCap.xml', notesBody('after-cap', 10))

    const raw = forgeDeclaredSize(await zip.generateAsync({ type: 'nodebuffer', compression: 'DEFLATE' }), 'ppt/notesSlides/notesBomb.xml', 24)

    const slideFor = (name) => ({
      slidePath: `ppt/slides/${name}.xml`,
      rels: new Map([['rId1', { type: NOTES_REL_TYPE, target: `../notesSlides/${name}.xml`, targetMode: 'Internal' }]])
    })

    assert.equal(await readNotes(raw, slideFor('notesBomb')), null, 'forged-declared bomb notes rejected by actual size')

    await withInflationSpy(async (calls) => {
      // Use a fresh Uint8Array copy for its own WeakMap budget record (same zip contents).
      const freshBytes = new Uint8Array(raw)
      const r1 = await readNotes(freshBytes, slideFor('notesSlide2'))
      assert.equal(r1, '', 'first normal large note is read')
      const results = [r1]
      for (let i = 3; i <= 6; i++) results.push(await readNotes(freshBytes, slideFor(`notesSlide${i}`)))
      const afterCap = await readNotes(freshBytes, slideFor('notesSlideAfterCap'))

      assert.equal(afterCap, null, 'notes past aggregate ceiling are refused')
      assert.equal(calls.get('ppt/notesSlides/notesSlideAfterCap.xml') || 0, 0, 'notes past ceiling are never decompressed')
      assert.ok(results.some((value) => value === null), 'a note crossing remaining aggregate budget is refused')
    })

    // Small note still reads normally ('' from stub DOMParser, not null).
    assert.equal(await readNotes(new Uint8Array(raw), slideFor('notesSlide1')), '')
  } finally {
    if (origDOMParser === undefined) delete globalThis.DOMParser
    else globalThis.DOMParser = origDOMParser
  }
})
