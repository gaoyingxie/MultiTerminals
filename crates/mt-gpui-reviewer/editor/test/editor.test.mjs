import assert from 'node:assert/strict'
import { after, before, test } from 'node:test'
import { asFormat, fixture, MAIN_TYPES } from './fixture.mjs'
import { launch, mockState, openEditor, postFile } from './harness.mjs'

let browser
let deck
before(async () => {
  browser = await launch()
  deck = await fixture()
})
after(async () => { await browser?.close() })

const opened = (frame) => frame.waitForFunction(() => document.getElementById('count').textContent !== '')
const identified = (frame) => frame.waitForFunction(() => document.getElementById('rp-file').textContent.startsWith('✓'))

/**
 * Waits until the slide is fully inside the viewport and no longer moving. `goToSlide` scrolls
 * asynchronously, so a rect read right after navigation can belong to the previous scroll position.
 */
const stableStage = (frame, index = 0) =>
  frame.evaluate(async (slideIndex) => {
    const read = () => {
      const item = document.querySelector(`#slides [data-slide-index="${slideIndex}"]`)
      const stage = item?.firstElementChild?.firstElementChild
      if (!stage) return null
      const rect = stage.getBoundingClientRect()
      const viewport = document.getElementById('viewport').getBoundingClientRect()
      return {
        x: rect.left,
        y: rect.top,
        width: rect.width,
        height: rect.height,
        visible: rect.top >= viewport.top - 1 && rect.bottom <= viewport.bottom + 1 && rect.width > 0
      }
    }
    let last = read()
    for (let attempt = 0; attempt < 180; attempt++) {
      await new Promise((resolve) => requestAnimationFrame(resolve))
      const next = read()
      if (!next) continue
      if (next.visible && last && Math.abs(next.x - last.x) < 0.5 && Math.abs(next.y - last.y) < 0.5) return next
      last = next
    }
    return last
  }, index)

async function pageOffset(page) {
  const box = await page.locator('#editor').boundingBox()
  return { x: box?.x ?? 0, y: box?.y ?? 0 }
}

/** A point 0..1 inside a slide, in page coordinates. */
async function pointOnSlide(page, frame, nx, ny, index = 0) {
  const stage = await stableStage(frame, index)
  if (!stage) throw new Error(`slide ${index} is not visible`)
  const offset = await pageOffset(page)
  return {
    x: offset.x + stage.x + stage.width * nx,
    y: offset.y + stage.y + stage.height * ny
  }
}

async function clickSlide(page, frame, nx, ny, index = 0) {
  const point = await pointOnSlide(page, frame, nx, ny, index)
  await page.mouse.click(point.x, point.y)
}

async function dragSlide(page, frame, from, to, index = 0) {
  const start = await pointOnSlide(page, frame, from[0], from[1], index)
  const end = await pointOnSlide(page, frame, to[0], to[1], index)
  await page.mouse.move(start.x, start.y)
  await page.mouse.down()
  await page.mouse.move(start.x + 20, start.y + 20, { steps: 5 })
  await page.mouse.move(end.x, end.y, { steps: 8 })
  await page.mouse.up()
}

async function enterReview(page, frame) {
  await frame.getByRole('button', { name: 'Review mode' }).click()
  await frame.waitForFunction(() => document.getElementById('toggle-review').getAttribute('aria-pressed') === 'true')
}

/**
 * Every value in the request inputs the mock recorded that Orca's host would refuse — `undefined`
 * properties and non-finite numbers, nested included. Read raw from inside the frame: the JSON
 * round-trip of `mockState` would hide an `undefined` property.
 */
function refusedInputValues(frame) {
  return frame.evaluate(() => {
    const bad = []
    const walk = (value, path) => {
      if (value === undefined) {
        bad.push(path)
        return
      }
      if (typeof value === 'number' && !Number.isFinite(value)) {
        bad.push(path)
        return
      }
      if (Array.isArray(value)) value.forEach((item, index) => walk(item, `${path}[${index}]`))
      else if (value && typeof value === 'object') {
        for (const key of Object.keys(value)) walk(value[key], path ? `${path}.${key}` : key)
      }
    }
    window.__mock.calls.forEach((call, index) => walk(call.input, `calls[${index}].input`))
    return bad
  })
}

/** Whether the last `sendReview` payload carries `key` as an own property, read before any JSON cleanup. */
function sentReviewHasKey(frame, key) {
  return frame.evaluate(
    (name) => window.__mock.sends.some((send) => Object.prototype.hasOwnProperty.call(send, name)),
    key
  )
}

async function addElementComment(page, frame, { nx, ny, text, index = 0 }) {
  await clickSlide(page, frame, nx, ny, index)
  await frame.waitForFunction(() => !document.getElementById('review-bubble').hidden)
  await frame.locator('#rb-text').fill(text)
  await frame.locator('#rb-text').press('Control+Enter')
  await frame.waitForFunction(() => document.getElementById('review-bubble').hidden)
}

async function addAreaComment(page, frame, { from, to, text, index = 0 }) {
  await dragSlide(page, frame, from, to, index)
  await frame.waitForFunction(() => !document.getElementById('review-bubble').hidden)
  await frame.locator('#rb-text').fill(text)
  await frame.locator('#rb-text').press('Control+Enter')
  await frame.waitForFunction(() => document.getElementById('review-bubble').hidden)
}

// ---------------------------------------------------------------------------
// The viewer's original behaviour, kept as regression coverage.

test('renders text, pictures, tables and charts in light and dark themes without CSP violations', async () => {
  for (const theme of ['light', 'dark']) {
    const { page, frame, errors } = await openEditor(browser, { theme })
    await postFile(page, deck)
    await opened(frame)
    assert.equal(await frame.locator('#count').textContent(), 'Slide 1 / 3')
    assert.equal(await frame.locator('#message').isHidden(), true)
    assert.match(await frame.locator('#slides').innerText(), /Quarterly review/)
    const picture = await frame.locator('#slides img').first().evaluate(async (image) => {
      await image.decode()
      return { data: image.src.startsWith('data:image/png'), width: image.naturalWidth }
    })
    assert.deepEqual(picture, { data: true, width: 8 })
    await frame.locator('#viewport').press('End')
    await frame.waitForFunction(() => document.querySelector('#slides canvas'))
    assert.match(await frame.locator('#slides').innerText(), /\$128,000/)
    assert.equal(await frame.locator('.footer .label').textContent(), 'Presentation · Read only')
    assert.deepEqual(errors, [])
    await page.close()
  }
})

test('navigates with buttons and keys, and zooms around fit', async () => {
  const { page, frame, errors } = await openEditor(browser, { width: 1000, height: 640 })
  await postFile(page, deck)
  await opened(frame)
  assert.equal(await frame.getByRole('button', { name: 'Previous slide' }).isDisabled(), true)
  await frame.getByRole('button', { name: 'Next slide' }).click()
  await frame.waitForFunction(() => document.getElementById('count').textContent === 'Slide 2 / 3')
  await frame.locator('#viewport').press('End')
  await frame.waitForFunction(() => document.getElementById('count').textContent === 'Slide 3 / 3')
  assert.equal(await frame.getByRole('button', { name: 'Next slide' }).isDisabled(), true)
  await frame.locator('#viewport').press('ArrowLeft')
  await frame.waitForFunction(() => document.getElementById('count').textContent === 'Slide 2 / 3')
  await frame.locator('#viewport').press('Home')
  await frame.waitForFunction(() => document.getElementById('count').textContent === 'Slide 1 / 3')

  const width = () => frame.locator('#viewport').evaluate((node) => node.scrollWidth)
  const fitted = await width()
  await frame.getByRole('button', { name: 'Zoom in', exact: true }).click()
  assert.equal(await frame.locator('#percent').textContent(), '125%')
  assert.ok(await width() > fitted)
  await frame.getByRole('button', { name: 'Fit to width', exact: true }).click()
  assert.equal(await frame.locator('#percent').textContent(), '100%')
  assert.equal(await width(), fitted)
  assert.deepEqual(errors, [])
  await page.close()
})

test('shows web links as copyable addresses instead of navigating the frame', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await frame.getByText('Visit the docs').click()
  assert.equal(await frame.locator('#link-bar').isVisible(), true)
  assert.equal(await frame.locator('#link').inputValue(), 'https://example.com/docs')
  assert.equal(await frame.locator('#count').textContent(), 'Slide 1 / 3')
  await frame.getByRole('button', { name: 'Close link address' }).click()
  assert.equal(await frame.locator('#link-bar').isHidden(), true)
  assert.deepEqual(errors, [])
  await page.close()
})

test('keeps the current slide when the file changes outside the editor', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await frame.getByRole('button', { name: 'Next slide' }).click()
  await frame.waitForFunction(() => document.getElementById('count').textContent === 'Slide 2 / 3')
  await postFile(page, deck)
  await frame.waitForFunction(() => document.getElementById('message').hidden)
  await frame.waitForFunction(() => document.getElementById('count').textContent === 'Slide 2 / 3')
  assert.deepEqual(errors, [])
  await page.close()
})

test('opens every supported presentation format', async () => {
  const extensions = Object.keys(MAIN_TYPES)
  for (const extension of extensions) {
    const { page, frame, errors } = await openEditor(browser)
    await postFile(page, await asFormat(deck, extension))
    await opened(frame)
    assert.equal(await frame.locator('#count').textContent(), 'Slide 1 / 3', extension)
    assert.match(await frame.locator('#slides').innerText(), /Quarterly review/, extension)
    assert.deepEqual(errors, [], extension)
    await page.close()
  }
})

test('reports a damaged file instead of rendering', async () => {
  const { page, frame } = await openEditor(browser)
  await postFile(page, Buffer.from('this is not a presentation'))
  await frame.waitForFunction(() => document.getElementById('message').getAttribute('role') === 'alert')
  assert.match(await frame.locator('#message').textContent(), /Unable to preview this presentation/)
  assert.equal(await frame.locator('#count').textContent(), '')
  assert.equal(await frame.getByRole('button', { name: 'Zoom in', exact: true }).isDisabled(), true)
  await page.close()
})

const slideIs = (frame, text) => frame.waitForFunction((t) => document.getElementById('count').textContent === t, text)

test('jumps to a slide typed into the slide number field', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  const input = frame.getByRole('textbox', { name: 'Go to slide number' })
  assert.equal(await input.inputValue(), '1')
  assert.equal(await frame.locator('#slide-total').textContent(), '/ 3')
  await input.fill('3')
  await input.press('Enter')
  await slideIs(frame, 'Slide 3 / 3')
  assert.equal(await input.inputValue(), '3')
  await input.fill('99')
  await input.press('Enter')
  await slideIs(frame, 'Slide 3 / 3')
  await input.fill('abc')
  await input.press('Enter')
  assert.equal(await input.inputValue(), '3')
  assert.deepEqual(errors, [])
  await page.close()
})

test('shows slide thumbnails that follow and drive navigation', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await frame.getByRole('button', { name: 'Slide thumbnails' }).click()
  const thumbs = frame.locator('#thumbs .thumb')
  assert.equal(await thumbs.count(), 3)
  await frame.waitForFunction(() => document.querySelectorAll('#thumbs [data-pptx-thumbnail]').length === 3)
  assert.match(await frame.locator('#thumbs').innerText(), /Quarterly review/)
  assert.equal(await thumbs.nth(0).getAttribute('aria-current'), 'true')
  await thumbs.nth(1).click()
  await slideIs(frame, 'Slide 2 / 3')
  assert.equal(await thumbs.nth(1).getAttribute('aria-current'), 'true')
  assert.equal(await thumbs.nth(0).getAttribute('aria-current'), null)
  await thumbs.nth(1).press('ArrowDown')
  await slideIs(frame, 'Slide 3 / 3')
  assert.equal(await frame.evaluate(() => document.activeElement.dataset.index), '2')
  await frame.getByRole('button', { name: 'Slide thumbnails' }).click()
  assert.equal(await frame.locator('#thumbs').isHidden(), true)
  assert.equal(await frame.locator('#thumbs [data-pptx-thumbnail]').count(), 0)
  assert.deepEqual(errors, [])
  await page.close()
})

test('finds text on any slide, steps through matches and outlines them', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await frame.locator('#viewport').press('Control+f')
  const box = frame.getByRole('searchbox', { name: 'Find in presentation' })
  assert.equal(await box.evaluate((node) => node === document.activeElement), true)
  await box.fill('$96,500')
  await frame.waitForFunction(() => document.getElementById('search-count').textContent === '1 of 1')
  await slideIs(frame, 'Slide 2 / 3')
  await frame.waitForFunction(() => document.querySelector('#slides [data-pptx-search-highlight]'))
  await box.fill('r')
  await frame.waitForFunction(() => /^\d+ of ([2-9]|\d\d+)$/.test(document.getElementById('search-count').textContent))
  const [first, total] = (await frame.locator('#search-count').textContent()).split(' of ').map(Number)
  assert.ok(total >= 3, `expected several matches, got ${total}`)
  assert.equal(await frame.locator('#count').textContent(), 'Slide 2 / 3')
  await box.press('Enter')
  assert.equal(await frame.locator('#search-count').textContent(), `${(first % total) + 1} of ${total}`)
  await box.press('Shift+Enter')
  assert.equal(await frame.locator('#search-count').textContent(), `${first} of ${total}`)
  for (let i = 1; i < first; i++) await box.press('Shift+Enter')
  assert.equal(await frame.locator('#search-count').textContent(), `1 of ${total}`)
  await box.press('Shift+Enter')
  assert.equal(await frame.locator('#search-count').textContent(), `${total} of ${total}`)
  await box.fill('nothing like this')
  await frame.waitForFunction(() => document.getElementById('search-count').textContent === 'No results')
  assert.equal(await frame.locator('#slides [data-pptx-search-highlight]').count(), 0)
  await box.press('Escape')
  assert.equal(await frame.locator('#search-bar').isHidden(), true)
  assert.deepEqual(errors, [])
  await page.close()
})

test('shows the speaker notes of the current slide', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await frame.getByRole('button', { name: 'Speaker notes' }).click()
  const notes = frame.locator('#notes-text')
  await frame.waitForFunction(() => /Welcome/.test(document.getElementById('notes-text').textContent))
  assert.equal(await notes.textContent(), 'Welcome everyone.\nKeep this under two minutes.')
  assert.equal(await frame.locator('#notes-title').textContent(), 'Notes · Slide 1')
  await frame.getByRole('button', { name: 'Next slide' }).click()
  await frame.waitForFunction(() => document.getElementById('notes-title').textContent === 'Notes · Slide 2')
  await frame.waitForFunction(() => document.getElementById('notes-text').textContent === 'No speaker notes for this slide.')
  await frame.getByRole('button', { name: 'Next slide' }).click()
  await frame.waitForFunction(() => document.getElementById('notes-text').textContent === 'Growth came from the North region.')
  assert.deepEqual(errors, [])
  await page.close()
})

test('fits the whole slide in a short editor and keeps fitting when it resizes', async () => {
  const { page, frame, errors } = await openEditor(browser, { width: 1200, height: 420 })
  await postFile(page, deck)
  await opened(frame)
  await frame.getByRole('button', { name: 'Fit whole slide' }).click()
  await frame.waitForFunction(() => document.getElementById('percent').textContent !== '100%')
  const fits = () => frame.evaluate(() => {
    const slide = document.querySelector('#slides [data-slide-index] > div')
    return slide.getBoundingClientRect().height <= document.getElementById('viewport').clientHeight
  })
  assert.equal(await fits(), true)
  const before = await frame.locator('#percent').textContent()
  await page.setViewportSize({ width: 1200, height: 600 })
  await frame.waitForFunction((p) => document.getElementById('percent').textContent !== p, before)
  assert.equal(await fits(), true)
  assert.equal(await frame.getByRole('button', { name: 'Fit whole slide' }).getAttribute('aria-pressed'), 'true')
  await frame.getByRole('button', { name: 'Fit to width', exact: true }).click()
  await frame.waitForFunction(() => document.getElementById('percent').textContent === '100%')
  assert.deepEqual(errors, [])
  await page.close()
})

test('reloads a changed file without blanking, and keeps the last good version on a bad save', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await frame.getByRole('button', { name: 'Next slide' }).click()
  await slideIs(frame, 'Slide 2 / 3')
  await frame.evaluate(() => {
    window.__blank = false
    new MutationObserver(() => {
      if (!document.getElementById('message').hidden) window.__blank = true
    }).observe(document.getElementById('message'), { attributes: true })
  })
  await postFile(page, deck)
  await frame.waitForFunction(() => document.getElementById('status').hidden)
  await slideIs(frame, 'Slide 2 / 3')
  assert.equal(await frame.evaluate(() => window.__blank), false)
  await postFile(page, Buffer.from('half-written file'))
  await frame.waitForFunction(() => /could not be read/.test(document.getElementById('status').textContent))
  assert.match(await frame.locator('#slides').innerText(), /Revenue/)
  assert.equal(await frame.locator('#message').isHidden(), true)
  await postFile(page, deck)
  await frame.waitForFunction(() => document.getElementById('status').hidden)
  assert.deepEqual(errors, [])
  await page.close()
})

// ---------------------------------------------------------------------------
// Review mode

test('identifies the open file and lists the workspace targets', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)
  assert.match(await frame.locator('#rp-file').textContent(), /decks\/quarterly\.pptx/)
  const calls = (await mockState(frame)).calls
  const resolve = calls.find((call) => call.name === 'resolveFile')
  assert.match(resolve.input.headHash, /^[0-9a-f]{64}$/)
  assert.ok(resolve.input.byteLength > 0)
  assert.equal(calls.some((call) => call.name === 'loadComments'), true)
  assert.equal(calls.some((call) => call.name === 'listTargets'), true)
  assert.deepEqual(await refusedInputValues(frame), [])
  assert.deepEqual(errors, [])
  await page.close()
})

test('the editor refuses input values the real Orca host refuses', async () => {
  const { page, frame, errors } = await openEditor(browser)
  const outcomes = await frame.evaluate(async () => {
    const attempt = async (label, input) => {
      try {
        await window.orca.plugin.request('sendReview', input)
        return `${label}:accepted`
      } catch (error) {
        return `${label}:${error.message}`
      }
    }
    return [
      await attempt('undefined-property', { target: { kind: 'chat', id: 'x' }, terminalId: undefined }),
      await attempt('nan', { comments: [{ rectNorm: { x: NaN } }] }),
      await attempt('infinity', { byteLength: Infinity }),
      await attempt('undefined-array-item', { comments: [undefined] }),
      await attempt('valid', { target: { kind: 'chat', id: 'x' } })
    ]
  })
  assert.deepEqual(outcomes, [
    'undefined-property:input: Invalid input',
    'nan:input: Invalid input',
    'infinity:input: Invalid input',
    'undefined-array-item:input: Invalid input',
    'valid:accepted'
  ])
  assert.deepEqual(errors, [])
  await page.close()
})

test('review mode picks elements and regions, numbers them, and sends the pending ones to the picked terminal', async () => {
  const { page, frame, errors } = await openEditor(browser, { width: 1280, height: 860 })
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)

  await enterReview(page, frame)
  assert.equal(await frame.locator('#toggle-review').getAttribute('aria-pressed'), 'true')

  // Hovering the title outlines it and names it.
  const hoverPoint = await pointOnSlide(page, frame, 0.5, 0.3)
  await page.mouse.move(hoverPoint.x, hoverPoint.y)
  await frame.waitForFunction(() => {
    const hover = document.getElementById('rv-hover')
    return !hover.hidden && /Quarterly review/.test(hover.dataset.label || '')
  })

  await addElementComment(page, frame, { nx: 0.5, ny: 0.3, text: 'Change the title to "Quarterly Review"' })
  await frame.waitForFunction(() => !document.getElementById('review-panel').hidden)
  assert.equal(await frame.locator('#rp-count').textContent(), '1')
  assert.equal(await frame.locator('.rp-card').count(), 1)
  assert.match(await frame.locator('.rp-card').first().innerText(), /#1/)
  assert.match(await frame.locator('.rp-card').first().innerText(), /Element/)
  assert.match(await frame.locator('.rp-card').first().innerText(), /Pending/)
  const titleAnchor = frame.locator('#rv-anchors .rv-anchor')
  assert.equal(await titleAnchor.count(), 1)
  assert.equal(await titleAnchor.first().locator('.rv-badge').textContent(), '#1')

  // A drag across the table on slide 2 becomes an area comment.
  await frame.getByRole('button', { name: 'Next slide' }).click()
  await slideIs(frame, 'Slide 2 / 3')
  await addAreaComment(page, frame, { from: [0.05, 0.25], to: [0.72, 0.7], text: 'Make the table numbers bold', index: 1 })
  await frame.waitForFunction(() => document.querySelectorAll('#rv-anchors .rv-anchor').length === 1)
  assert.equal(await frame.locator('#rp-count').textContent(), '2')
  const areaCard = frame.locator('.rp-card').filter({ hasText: '#2' })
  assert.match(await areaCard.innerText(), /Area/)
  assert.match(await areaCard.innerText(), /Make the table numbers bold/)

  // Filters: current page first, then everything.
  await frame.locator('[data-filter-slide="current"]').click()
  assert.equal(await frame.locator('.rp-card').count(), 1)
  assert.match(await frame.locator('.rp-card').first().innerText(), /#2/)
  await frame.locator('[data-filter-slide="all"]').click()
  assert.equal(await frame.locator('.rp-card').count(), 2)

  // The busiest chat of the workspace is picked by default; labels name the kind and live state.
  assert.equal(await frame.locator('#rp-terminal').inputValue(), 'chat:9e03b3c9-b160-43a0-9839-137b8cee0809')
  assert.deepEqual(await frame.locator('#rp-terminal option').allInnerTexts(), [
    '[Chat] Greeting · claude (idle)',
    '[Terminal] Claude (working)',
    '[Terminal] Codex (done)',
    '[Terminal] zsh',
    '[New] Claude Chat',
    '[New] Codex Chat'
  ])

  // Send every pending comment to the Codex terminal instead of the default chat.
  await frame.locator('#rp-terminal').selectOption('terminal:t-codex')
  await frame.locator('#rp-send-all').click()
  await frame.waitForFunction(() => window.__mock.sends.length === 1)
  const send = (await mockState(frame)).sends[0]
  assert.equal(send.target.kind, 'terminal')
  assert.equal(send.target.id, 't-codex')
  assert.equal(send.terminalId, 't-codex')
  assert.equal(send.relativePath, 'decks/quarterly.pptx')
  assert.equal(send.comments.length, 2)
  // No payload anywhere carries a value Orca's host would refuse (undefined, NaN, Infinity).
  assert.deepEqual(await refusedInputValues(frame), [])
  assert.deepEqual(send.comments.map((comment) => comment.number), [1, 2])
  assert.deepEqual(send.comments.map((comment) => comment.mode).sort(), ['area', 'element'])
  await frame.waitForFunction(() => document.getElementById('rp-send-all').disabled)
  // The panel stays on "Pending" with a clean canvas for the next round, and says what happened.
  assert.equal(await frame.locator('[data-filter-status="pending"]').getAttribute('aria-pressed'), 'true')
  assert.equal(await frame.locator('.rp-card').count(), 0)
  assert.match(await frame.locator('.rp-empty').textContent(), /This round of comments has been sent/)
  assert.match(await frame.locator('.rp-empty').textContent(), /switch to "Sent"/)
  assert.equal(await frame.locator('#rv-anchors .rv-anchor').count(), 0)
  assert.match(await frame.locator('#rp-status').textContent(), /Sent 2 comments to terminal: Codex/)

  // The sent cards are under "Sent"; resolving one moves it out of that view but keeps it under "All".
  await frame.locator('[data-filter-slide="all"]').click()
  await frame.locator('[data-filter-status="sent"]').click()
  assert.equal(await frame.locator('.rp-card').count(), 2)
  await frame.locator('.rp-card').first().getByRole('button', { name: 'Mark resolved' }).click()
  await frame.waitForFunction(() => document.querySelectorAll('.rp-card').length === 1)
  await frame.locator('[data-filter-status="any"]').click()
  assert.equal(await frame.locator('.rp-card').count(), 2)
  assert.equal(await frame.locator('.rp-status-resolved').count(), 1)
  await frame.locator('[data-filter-status="pending"]').click()
  assert.equal(await frame.locator('.rp-card').count(), 0)
  await frame.locator('[data-filter-status="any"]').click()

  // Comments survive the file being saved again outside the editor. Both anchors stay off the
  // canvas: one is resolved, the other was already sent, and "Show sent on canvas" is still off.
  await postFile(page, deck)
  await frame.waitForFunction(() => document.getElementById('status').hidden)
  await slideIs(frame, 'Slide 2 / 3')
  await frame.waitForFunction(() => document.querySelectorAll('#rv-anchors .rv-anchor').length === 0)
  assert.equal(await frame.locator('#rv-anchors .rv-anchor').count(), 0)
  assert.equal(await frame.locator('#rp-count').textContent(), '2')
  assert.equal((await mockState(frame)).sends.length, 1)

  // Everything typed is persisted through saveComments, resolution included.
  await frame.waitForFunction(() => {
    const saves = window.__mock.saves
    return saves.length > 0 && saves[saves.length - 1].comments.some((comment) => comment.status === 'resolved')
  })
  const saves = (await mockState(frame)).saves
  const last = saves[saves.length - 1]
  assert.equal(last.fileKey, 'G:/mock/workspace::decks/quarterly.pptx')
  assert.equal(last.comments.length, 2)
  assert.equal(last.comments[0].mode, 'element')
  assert.match(last.comments[0].node.textPreview, /Quarterly review/)
  assert.equal(last.comments[0].rectNorm.w > 0, true)
  assert.equal(last.comments[1].mode, 'area')
  assert.deepEqual(errors, [])
  await page.close()
})

test('keeps the canvas clean between rounds, locates sent and resolved cards, and wraps the round up', async () => {
  const { page, frame, errors } = await openEditor(browser, { width: 1400, height: 900 })
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)
  await enterReview(page, frame)

  // Round one: one element comment on slide 1, one area comment on slide 2.
  await addElementComment(page, frame, { nx: 0.5, ny: 0.3, text: 'Change the title' })
  await frame.getByRole('button', { name: 'Next slide' }).click()
  await slideIs(frame, 'Slide 2 / 3')
  await addAreaComment(page, frame, { from: [0.05, 0.25], to: [0.72, 0.7], text: 'Bold the numbers', index: 1 })

  // The status filters carry their counts, and "Pending" is where reviewing starts.
  assert.equal(await frame.locator('[data-filter-status="pending"]').textContent(), 'Pending (2)')
  assert.equal(await frame.locator('[data-filter-status="sent"]').textContent(), 'Sent (0)')
  assert.equal(await frame.locator('[data-filter-status="any"]').textContent(), 'All (2)')
  assert.equal(await frame.locator('[data-filter-status="pending"]').getAttribute('aria-pressed'), 'true')
  await frame.locator('[data-filter-slide="all"]').click()
  assert.equal(await frame.locator('.rp-card').count(), 2)
  assert.equal(await frame.locator('#rv-anchors .rv-anchor').count(), 1)

  // Send the round: the panel stays on "Pending" with the empty-state guidance, and the sent
  // anchor leaves the canvas until it is asked for.
  await frame.locator('#rp-terminal').selectOption('terminal:t-codex')
  await frame.locator('#rp-send-all').click()
  await frame.waitForFunction(() => window.__mock.sends.length === 1)
  await frame.waitForFunction(() => document.getElementById('rp-send-all').disabled)
  assert.equal(await frame.locator('[data-filter-status="pending"]').getAttribute('aria-pressed'), 'true')
  assert.equal(await frame.locator('[data-filter-status="pending"]').textContent(), 'Pending (0)')
  assert.equal(await frame.locator('[data-filter-status="sent"]').textContent(), 'Sent (2)')
  assert.equal(await frame.locator('.rp-card').count(), 0)
  assert.match(await frame.locator('.rp-empty').textContent(), /This round of comments has been sent.*"Sent"/)
  assert.equal(await frame.locator('#rv-anchors .rv-anchor').count(), 0)
  assert.match(await frame.locator('#rp-status').textContent(), /Sent 2 comments/)

  // "Show sent on canvas" overlays the previous round on the canvas, faded, and only while it is on.
  await frame.locator('#rp-show-sent').check()
  await frame.waitForFunction(() => {
    const anchor = document.querySelector('#rv-anchors .rv-anchor.rv-sent')
    return Boolean(anchor && anchor.querySelector('.rv-badge')?.textContent === '#2')
  })
  await frame.locator('#rp-show-sent').uncheck()
  await frame.waitForFunction(() => document.querySelectorAll('#rv-anchors .rv-anchor').length === 0)

  // Locating a sent card jumps to its slide and shows its anchor for a moment, even with the
  // canvas toggle off; the canvas is clean again afterwards.
  await frame.locator('[data-filter-status="sent"]').click()
  assert.equal(await frame.locator('.rp-card').count(), 2)
  await frame.locator('.rp-card').filter({ hasText: '#1' }).getByRole('button', { name: 'Locate' }).click()
  await slideIs(frame, 'Slide 1 / 3')
  await frame.waitForFunction(() => {
    const anchor = document.querySelector('#rv-anchors .rv-anchor.rv-flash')
    return Boolean(anchor && anchor.querySelector('.rv-badge')?.textContent === '#1')
  })
  await frame.waitForFunction(() => document.querySelectorAll('#rv-anchors .rv-anchor').length === 0, null, { timeout: 5000 })

  // "Resolve all sent" closes the sent round in one click.
  assert.equal(await frame.locator('#rp-resolve-sent').isDisabled(), false)
  assert.equal(await frame.locator('#rp-resolve-sent').textContent(), 'Resolve all sent (2)')
  assert.equal(await frame.locator('#rp-clear-resolved').isDisabled(), true)
  await frame.locator('#rp-resolve-sent').click()
  await frame.waitForFunction(() => document.getElementById('rp-resolve-sent').textContent === 'Resolve all sent (0)')
  assert.equal(await frame.locator('#rp-clear-resolved').textContent(), 'Clear resolved (2)')
  assert.equal(await frame.locator('#rp-clear-resolved').isDisabled(), false)
  assert.equal(await frame.locator('[data-filter-status="sent"]').textContent(), 'Sent (0)')

  // A resolved card can be located the same way, and flashes on its own slide.
  await frame.locator('[data-filter-status="any"]').click()
  assert.equal(await frame.locator('.rp-card').count(), 2)
  await frame.locator('.rp-card').filter({ hasText: '#2' }).getByRole('button', { name: 'Locate' }).click()
  await slideIs(frame, 'Slide 2 / 3')
  await frame.waitForFunction(() => {
    const anchor = document.querySelector('#rv-anchors .rv-anchor.rv-flash')
    return Boolean(anchor && anchor.querySelector('.rv-badge')?.textContent === '#2')
  })
  await frame.waitForFunction(() => document.querySelectorAll('#rv-anchors .rv-anchor').length === 0, null, { timeout: 5000 })

  // "Clear resolved" removes the wrapped-up round from the list and storage, so numbering restarts.
  await frame.locator('#rp-clear-resolved').click()
  await frame.waitForFunction(() => document.getElementById('rp-count').textContent === '0')
  assert.equal(await frame.locator('.rp-card').count(), 0)
  await frame.waitForFunction(() => {
    const saves = window.__mock.saves
    return saves.length > 0 && saves[saves.length - 1].comments.length === 0
  })
  assert.equal(await frame.locator('#rp-show-sent').isChecked(), false)
  await addElementComment(page, frame, { nx: 0.5, ny: 0.12, text: 'New round: larger font', index: 1 })
  await frame.waitForFunction(() => {
    const badge = document.querySelector('#rv-anchors .rv-badge')
    return Boolean(badge && badge.textContent === '#1')
  })
  assert.match(await frame.locator('.rp-card').first().innerText(), /#1/)
  assert.equal(await frame.locator('[data-filter-status="pending"]').textContent(), 'Pending (1)')
  assert.deepEqual(errors, [])
  await page.close()
})

test('defaults to the busiest chat of the workspace and delivers there with no terminal open', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await frame.evaluate(() => {
    window.__mock.targets = [
      {
        targetKey: 'chat:greeting-session',
        kind: 'chat',
        id: 'greeting-session',
        title: 'Greeting',
        agent: 'claude',
        state: 'working',
        groupLabel: 'Workspace',
        detail: ''
      },
      { targetKey: 'new:claude', kind: 'new', id: 'claude', title: 'Claude Chat', agent: 'claude', state: null, groupLabel: 'New', detail: '' },
      { targetKey: 'new:codex', kind: 'new', id: 'codex', title: 'Codex Chat', agent: 'codex', state: null, groupLabel: 'New', detail: '' }
    ]
  })
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)

  // The chat is selected without any terminal, and the dropdown is usable.
  assert.equal(await frame.locator('#rp-terminal').inputValue(), 'chat:greeting-session')
  assert.equal(await frame.locator('#rp-terminal').isDisabled(), false)
  assert.deepEqual(await frame.locator('#rp-terminal option').allInnerTexts(), [
    '[Chat] Greeting · claude (working)',
    '[New] Claude Chat',
    '[New] Codex Chat'
  ])

  await enterReview(page, frame)
  await addElementComment(page, frame, { nx: 0.5, ny: 0.3, text: 'Make the title bigger' })
  assert.equal(await frame.locator('#rp-send-all').isDisabled(), false)
  await frame.locator('#rp-send-all').click()
  await frame.waitForFunction(() => window.__mock.sends.length === 1)
  const send = (await mockState(frame)).sends[0]
  assert.equal(send.target.kind, 'chat')
  assert.equal(send.target.id, 'greeting-session')
  assert.equal(send.terminalId, undefined)
  // The chat payload leaves the legacy terminalId key out entirely rather than sending undefined.
  assert.equal(await sentReviewHasKey(frame, 'terminalId'), false)
  assert.equal(send.comments.length, 1)
  assert.deepEqual(await refusedInputValues(frame), [])
  await frame.waitForFunction(() => /Sent 1 comment to chat: Greeting/.test(document.getElementById('rp-status').textContent))
  assert.deepEqual(errors, [])
  await page.close()
})

test('falls back to a new chat when the workspace has no chat or terminal open', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await frame.evaluate(() => {
    window.__mock.targets = [
      { targetKey: 'new:claude', kind: 'new', id: 'claude', title: 'Claude Chat', agent: 'claude', state: null, groupLabel: 'New', detail: '' },
      { targetKey: 'new:codex', kind: 'new', id: 'codex', title: 'Codex Chat', agent: 'codex', state: null, groupLabel: 'New', detail: '' }
    ]
  })
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)
  assert.equal(await frame.locator('#rp-terminal').inputValue(), 'new:claude')
  assert.deepEqual(await frame.locator('#rp-terminal option').allInnerTexts(), ['[New] Claude Chat', '[New] Codex Chat'])

  await enterReview(page, frame)
  await addElementComment(page, frame, { nx: 0.5, ny: 0.3, text: 'Use a different template' })
  await frame.locator('#rp-terminal').selectOption('new:codex')
  await frame.locator('#rp-send-all').click()
  await frame.waitForFunction(() => window.__mock.sends.length === 1)
  const send = (await mockState(frame)).sends[0]
  assert.equal(send.target.kind, 'new')
  assert.equal(send.target.id, 'codex')
  await frame.waitForFunction(() => /Sent 1 comment in a new chat: Codex Chat/.test(document.getElementById('rp-status').textContent))
  assert.deepEqual(errors, [])
  await page.close()
})

test('clicking a grouped shape inside a group comments on the child, and delete removes it', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)
  await enterReview(page, frame)

  const point = await pointOnSlide(page, frame, 0.15, 0.79, 0)
  await page.mouse.move(point.x, point.y)
  await frame.waitForFunction(() => {
    const hover = document.getElementById('rv-hover')
    return !hover.hidden && /Grouped label/.test(hover.dataset.label || '')
  })
  await clickSlide(page, frame, 0.15, 0.79, 0)
  await frame.waitForFunction(() => !document.getElementById('review-bubble').hidden)
  assert.match(await frame.locator('#rb-title').textContent(), /Grouped label/)
  await frame.locator('#rb-text').fill('Change the color of the box in this group')
  await frame.locator('#rb-text').press('Control+Enter')

  await frame.waitForFunction(() => window.__mock.saves.length > 0)
  await frame.waitForFunction(() => {
    const saves = window.__mock.saves
    return saves.length > 0 && saves[saves.length - 1].comments.length === 1
  })
  const comment = (await mockState(frame)).saves.at(-1).comments[0]
  assert.equal(comment.mode, 'element')
  assert.equal(comment.node.name, 'Grouped Box')
  assert.equal(comment.node.type, 'shape')
  assert.match(comment.node.textPreview, /Grouped label/)
  // The group maps child coordinates into slide space: the box sits at 10%..20% of the width.
  assert.ok(Math.abs(comment.rectNorm.x - 0.1) < 0.01, `rect x ${comment.rectNorm.x}`)
  assert.ok(Math.abs(comment.rectNorm.w - 0.1) < 0.01, `rect w ${comment.rectNorm.w}`)

  // Editing in the card saves the new text.
  await frame.locator('.rp-card').first().getByRole('button', { name: 'Edit' }).click()
  await frame.locator('.rp-edit').fill('Make the box in this group blue')
  await frame.locator('.rp-card').first().getByRole('button', { name: 'Save' }).click()
  await frame.waitForFunction(() => {
    const saves = window.__mock.saves
    return saves.length > 0 && saves[saves.length - 1].comments[0]?.text === 'Make the box in this group blue'
  })
  assert.match(await frame.locator('.rp-card').first().innerText(), /Make the box in this group blue/)

  await frame.locator('.rp-card').first().getByRole('button', { name: 'Delete' }).click()
  await frame.waitForFunction(() => document.getElementById('rp-count').textContent === '0')
  await frame.waitForFunction(() => {
    const saves = window.__mock.saves
    return saves.length > 0 && saves[saves.length - 1].comments.length === 0
  })
  assert.equal(await frame.locator('#rv-anchors .rv-anchor').count(), 0)
  assert.deepEqual(errors, [])
  await page.close()
})

test('a comment being re-edited keeps focus and accepts typing after clicking into its textarea', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)
  await enterReview(page, frame)
  await addElementComment(page, frame, { nx: 0.5, ny: 0.3, text: 'Change the title' })

  const card = frame.locator('.rp-card').first()
  await card.getByRole('button', { name: 'Edit' }).click()
  const editor = frame.locator('.rp-edit')
  await editor.click()
  // The click inside the editor must not rebuild the card under the pointer: the same textarea
  // keeps focus and receives the keys. A "c" typed here is text, not the Review-mode shortcut.
  await page.keyboard.type(' OKc')
  assert.equal(await editor.evaluate((node) => node === document.activeElement), true)
  assert.equal(await editor.inputValue(), 'Change the title OKc')
  assert.equal(await frame.locator('#toggle-review').getAttribute('aria-pressed'), 'true')

  await card.getByRole('button', { name: 'Save' }).click()
  await frame.waitForFunction(
    () => document.querySelector('.rp-card .rp-text')?.textContent === 'Change the title OKc'
  )
  await frame.waitForFunction(() => {
    const saves = window.__mock.saves
    return saves.length > 0 && saves[saves.length - 1].comments[0]?.text === 'Change the title OKc'
  })
  assert.deepEqual(errors, [])
  await page.close()
})

test('a hovered anchor badge shows an edited comment as a wide, horizontally wrapped tooltip', async () => {
  const { page, frame, errors } = await openEditor(browser, { width: 1280, height: 860 })
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)
  await enterReview(page, frame)
  await addElementComment(page, frame, { nx: 0.5, ny: 0.3, text: 'Old comment' })

  // Edit the comment from the panel, then look at the badge on the canvas.
  const card = frame.locator('.rp-card').first()
  await card.getByRole('button', { name: 'Edit' }).click()
  await frame.locator('.rp-edit').fill('This line about the client architecture probably is not needed; consider removing or shortening it.')
  await card.getByRole('button', { name: 'Save' }).click()
  await frame.waitForFunction(() => document.querySelector('.rp-card .rp-text')?.textContent?.includes('This line about the client architecture'))

  const badge = frame.locator('.rv-badge').first()
  await badge.hover()
  const tip = await badge.evaluate((node) => {
    const style = getComputedStyle(node, '::after')
    return {
      display: style.display,
      width: parseFloat(style.width),
      height: parseFloat(style.height),
      content: style.content
    }
  })
  assert.equal(tip.display, 'block')
  assert.match(tip.content, /#1 · This line about the client architecture/)
  // A readable horizontal bubble: many characters per line inside the 220px cap, not a
  // one-character-wide vertical strip squeezed into the badge's own width.
  assert.ok(tip.width >= 120, `tooltip should use the available width, got ${JSON.stringify(tip)}`)
  assert.ok(tip.width <= 250, `tooltip should stay capped, got ${JSON.stringify(tip)}`)
  assert.ok(tip.height <= 60, `tooltip should wrap into a couple of lines, got ${JSON.stringify(tip)}`)
  assert.deepEqual(errors, [])
  await page.close()
})

test('an unmatched file still shows comments locally and can be sent without a path hint', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await frame.evaluate(() => {
    window.__mock.identity = {
      workspaceId: 'ws-1',
      workspacePath: 'G:/mock/workspace',
      relativePath: null,
      fileName: null,
      fileKey: 'unmatched:123:abc',
      fallbackKey: 'unmatched:123:abc',
      match: false
    }
  })
  await postFile(page, deck)
  await opened(frame)
  await frame.waitForFunction(() => /No matching file found in the workspace/.test(document.getElementById('rp-file').textContent))
  await enterReview(page, frame)
  await addElementComment(page, frame, { nx: 0.5, ny: 0.3, text: 'Local comment' })
  assert.equal(await frame.locator('#rp-count').textContent(), '1')
  assert.equal(await frame.locator('#rp-file-hint').isVisible(), true)
  assert.equal(await frame.locator('#rp-send-all').isDisabled(), false)
  await frame.waitForFunction(() => window.__mock.saves.length > 0)
  assert.equal((await mockState(frame)).saves.at(-1).fileKey, 'unmatched:123:abc')

  await frame.locator('#rp-send-all').click()
  await frame.waitForFunction(() => window.__mock.sends.length === 1)
  const send = (await mockState(frame)).sends[0]
  assert.equal(send.matched, false)
  assert.equal(send.relativePath, '')
  assert.equal(send.fileLabel, '')
  assert.equal(send.target.kind, 'chat')
  await frame.waitForFunction(() => /Sent 1 comment to chat: Greeting/.test(document.getElementById('rp-status').textContent))
  assert.deepEqual(await refusedInputValues(frame), [])
  assert.deepEqual(errors, [])
  await page.close()
})

test('an unmatched file sends the typed path hint as its path and label', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await frame.evaluate(() => {
    window.__mock.identity = {
      workspaceId: 'ws-1',
      workspacePath: 'G:/mock/workspace',
      relativePath: null,
      fileName: null,
      fileKey: 'unmatched:123:abc',
      fallbackKey: 'unmatched:123:abc',
      match: false
    }
  })
  await postFile(page, deck)
  await opened(frame)
  await frame.waitForFunction(() => /No matching file found in the workspace/.test(document.getElementById('rp-file').textContent))
  await enterReview(page, frame)
  await addElementComment(page, frame, { nx: 0.5, ny: 0.3, text: 'Comment with path' })
  await frame.locator('#rp-file-hint').fill('D:/work/qa/quarterly-review.pptx')
  await frame.locator('#rp-send-all').click()
  await frame.waitForFunction(() => window.__mock.sends.length === 1)
  const send = (await mockState(frame)).sends[0]
  assert.equal(send.matched, false)
  assert.equal(send.relativePath, 'D:/work/qa/quarterly-review.pptx')
  assert.equal(send.fileLabel, 'quarterly-review.pptx')
  assert.deepEqual(await refusedInputValues(frame), [])
  assert.deepEqual(errors, [])
  await page.close()
})

test('C toggles Review mode and Escape cancels an open comment', async () => {
  const { page, frame, errors } = await openEditor(browser)
  await postFile(page, deck)
  await opened(frame)
  await identified(frame)
  await frame.locator('#viewport').focus()
  await frame.locator('#viewport').press('c')
  assert.equal(await frame.locator('#toggle-review').getAttribute('aria-pressed'), 'true')
  await clickSlide(page, frame, 0.5, 0.3)
  await frame.waitForFunction(() => !document.getElementById('review-bubble').hidden)
  await frame.locator('#rb-text').press('Escape')
  await frame.waitForFunction(() => document.getElementById('review-bubble').hidden)
  assert.equal(await frame.locator('#rp-count').textContent(), '0')
  await frame.locator('#viewport').press('c')
  assert.equal(await frame.locator('#toggle-review').getAttribute('aria-pressed'), 'false')
  assert.deepEqual(errors, [])
  await page.close()
})