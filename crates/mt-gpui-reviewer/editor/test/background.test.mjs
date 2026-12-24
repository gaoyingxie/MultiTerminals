// Slide backgrounds. A slide without an explicit <p:bg> inherits its background from the layout,
// which usually references bg1. Resolving that reference needs the master's clrMap and the theme
// the master links to. When the theme part lives outside ppt/theme/ the renderer's package reader
// used to skip it, leaving every theme color — the background included — at #000000.
import assert from 'node:assert/strict'
import { after, before, test } from 'node:test'
import { fixture, masterThemeDeck } from './fixture.mjs'
import { launch, openEditor, postFile } from './harness.mjs'

let browser
before(async () => { browser = await launch() })
after(async () => { await browser?.close() })

const opened = (frame) => frame.waitForFunction(() => document.getElementById('count').textContent !== '')

/** The background the renderer painted on a slide's stage, as computed CSS. */
function stageBackground(frame, index) {
  return frame.evaluate((slideIndex) => {
    const stage = document.querySelector(`#slides [data-slide-index="${slideIndex}"]`)?.firstElementChild?.firstElementChild
    return stage ? getComputedStyle(stage).backgroundColor : null
  }, index)
}

test('slides without an explicit background inherit the layout’s white bg1 background', async () => {
  const deck = await fixture()
  for (const theme of ['light', 'dark']) {
    const { page, frame, errors } = await openEditor(browser, { theme })
    await postFile(page, deck)
    await opened(frame)
    // Slide 1 paints its own beige background; slides 2 and 3 have none and inherit bg1.
    assert.equal(await stageBackground(frame, 0), 'rgb(251, 245, 230)', theme)
    assert.equal(await stageBackground(frame, 1), 'rgb(255, 255, 255)', theme)
    assert.equal(await stageBackground(frame, 2), 'rgb(255, 255, 255)', theme)
    assert.deepEqual(errors, [], theme)
    await page.close()
  }
})

test('resolves bg1 through a master theme stored outside ppt/theme/', async () => {
  const deck = await masterThemeDeck()
  for (const theme of ['light', 'dark']) {
    const { page, frame, errors } = await openEditor(browser, { theme })
    await postFile(page, deck)
    await opened(frame)
    assert.equal(await stageBackground(frame, 1), 'rgb(255, 255, 255)', theme)
    assert.equal(await stageBackground(frame, 2), 'rgb(255, 255, 255)', theme)
    assert.deepEqual(errors, [], theme)
    await page.close()
  }
})

test('keeps a dark theme background dark instead of forcing white', async () => {
  // lt1 = #172030: the same path a light deck takes, with lt1 set to the deck's dark navy.
  const deck = await masterThemeDeck({ lt1: '172030' })
  for (const theme of ['light', 'dark']) {
    const { page, frame, errors } = await openEditor(browser, { theme })
    await postFile(page, deck)
    await opened(frame)
    assert.equal(await stageBackground(frame, 1), 'rgb(23, 32, 48)', theme)
    assert.equal(await stageBackground(frame, 2), 'rgb(23, 32, 48)', theme)
    assert.deepEqual(errors, [], theme)
    await page.close()
  }
})
