// Charts stored outside `ppt/charts/`. The renderer's package reader collects chart parts only from
// that folder, so a producer that files them elsewhere left the slide pointing at a part the built
// presentation never received: PowerPoint showed the chart, the viewer showed its dashed
// "Chart not found" placeholder. The deck that prompted this keeps four charts in
// `ppt/slides/charts/`; the fixtures below reproduce that layout.
import assert from 'node:assert/strict'
import { after, before, test } from 'node:test'
import { chartBehindDotDot, chartOutsideChartsDir, fixture, smartArtDeck } from './fixture.mjs'
import { launch, openEditor, postFile } from './harness.mjs'

let browser
before(async () => { browser = await launch() })
after(async () => { await browser?.close() })

const opened = (frame) => frame.waitForFunction(() => document.getElementById('count').textContent !== '')

/** Waits until the lazy renderer has painted the slide's chart canvas with real content. */
const chartPainted = (frame, index) =>
  frame.waitForFunction(
    (slideIndex) => {
      const canvas = document.querySelector(`#slides [data-slide-index="${slideIndex}"] canvas`)
      if (!canvas || canvas.width === 0) return false
      const { data } = canvas.getContext('2d').getImageData(0, 0, canvas.width, canvas.height)
      let ink = 0
      for (let p = 0; p < data.length; p += 4) {
        if (data[p + 3] === 0) continue
        if (data[p] > 248 && data[p + 1] > 248 && data[p + 2] > 248) continue
        ink++
      }
      return ink > 500
    },
    index,
    { timeout: 20000 }
  )

/** What the slide's stage shows: the placeholder text, and the ink the chart canvas actually carries. */
function chartStage(frame, index) {
  return frame.evaluate((slideIndex) => {
    const item = document.querySelector(`#slides [data-slide-index="${slideIndex}"]`)
    const canvas = item?.querySelector('canvas')
    if (!canvas) return { canvas: false, text: item?.innerText ?? '' }
    const { data } = canvas.getContext('2d').getImageData(0, 0, canvas.width, canvas.height)
    let ink = 0
    const colors = new Set()
    for (let p = 0; p < data.length; p += 4) {
      if (data[p + 3] === 0) continue
      if (data[p] > 248 && data[p + 1] > 248 && data[p + 2] > 248) continue
      ink++
      if (colors.size < 64) colors.add(`${data[p]},${data[p + 1]},${data[p + 2]}`)
    }
    return { canvas: true, ink, colors: colors.size, text: item.innerText }
  }, index)
}

/** Opens the deck, moves to the chart slide (the last one) and reports the stage. */
async function renderChartSlide(deck) {
  const editor = await openEditor(browser)
  await postFile(editor.page, deck)
  await opened(editor.frame)
  await editor.frame.locator('#viewport').press('End')
  await editor.frame.waitForFunction(() => document.getElementById('count').textContent === 'Slide 3 / 3')
  await chartPainted(editor.frame, 2)
  return editor
}

for (const [name, build] of [
  ['ppt/slides/charts/', chartOutsideChartsDir],
  ['ppt/media/charts/ behind a ../ target', chartBehindDotDot]
]) {
  test(`renders a chart filed under ${name} instead of Chart not found`, async () => {
    const { page, frame, errors } = await renderChartSlide(await build())
    const stage = await chartStage(frame, 2)
    assert.equal(stage.canvas, true)
    assert.doesNotMatch(stage.text, /Chart not found/)
    // Two series colours, axis labels and the frame: a placeholder canvas would be uniformly blank.
    assert.ok(stage.ink > 500, `chart canvas carries ${stage.ink} inked pixels`)
    assert.ok(stage.colors > 2, `chart canvas carries ${stage.colors} distinct colours`)
    assert.deepEqual(errors, [])
    await page.close()
  })
}

test('keeps rendering a chart the reader already collects from ppt/charts/', async () => {
  const { page, frame, errors } = await renderChartSlide(await fixture())
  const stage = await chartStage(frame, 2)
  assert.equal(stage.canvas, true)
  assert.doesNotMatch(stage.text, /Chart not found/)
  assert.ok(stage.ink > 500, `chart canvas carries ${stage.ink} inked pixels`)
  assert.deepEqual(errors, [])
  await page.close()
})

test('renders SmartArt whose drawing part is filed outside ppt/diagrams/', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, await smartArtDeck())
  await opened(frame)
  await frame.locator('#viewport').press('End')
  await frame.waitForFunction(() => document.getElementById('count').textContent === 'Slide 3 / 3')
  // The viewer draws a diagram by reading its drawing part's spTree; with the part unregistered the
  // whole graphic frame is dropped and only the slide's own text remains.
  await frame.waitForFunction(() => document.querySelector('#slides [data-slide-index="2"]')?.innerText.includes('SmartArt box'))
  const box = await frame.evaluate(() =>
    document.querySelector('#slides [data-slide-index="2"]')?.innerText
  )
  assert.match(box, /SmartArt box/)
  assert.deepEqual(errors, [])
  await page.close()
})
