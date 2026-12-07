import { readFileSync } from 'node:fs'
import { test } from 'one/test'
import { jumpToLatestButton } from '../interface/tm/mobile/jumpToLatestButtonContract'
import { PHONE_CHAT_DRAFT, PHONE_CHAT_FLEET, PHONE_CHAT_LIVE_ID, PHONE_CHAT_SESSION_ID, PHONE_CHAT_STRESS_REPLY_SEQ, PHONE_CHAT_TAIL_ID } from '../interface/tm/mobile/phoneChatFixture'
import { type ChatFrame, type FixtureAction, FIXTURE_COMMANDS, isVisibleInChat, LAST_MESSAGE, readChatFrame, ROW_PREFIX, settledAtEnd } from './phoneChat.frames'

type Rect = { x: number; y: number; width: number; height: number }
type Selector = { testId: string } | { role: string; name: string } | { text: string }
type Point = { x: number; y: number }
type Touch = Point & { pointerId: number; phase: 'down' | 'move' | 'up' | 'cancel'; atMs: number }
type App = {
  clock: { advance(ms: number): Promise<void> }
  tap(selector: Selector): Promise<void>
  count(selector: Selector): Promise<number>
  close(): Promise<void>
}
type Driver = App & {
  interactions: {
    bounds(selector: Selector): Rect | Promise<Rect>
    listRowPresentation(selector: Selector): { clip: number; offset: number; opacity: number }
    touch(samples: Touch[]): Promise<void>
  }
}
type WebDriver = App & {
  errors: string[]
  page: {
    evaluate<Args extends unknown[], Result>(fn: (...args: Args) => Result, ...args: Args): Promise<Awaited<Result>>
    mouse: { wheel(x: number, y: number, deltaY: number): Promise<unknown> }
  }
}
type ChatDriver = Driver | WebDriver
type Trace = { from: number; to: number; settleFrame: number; frames: number[] }

// frame geometry and the browser page are private to the One test drivers.
const driverSession = () =>
  (globalThis as unknown as Record<symbol, { open(options: object): Promise<ChatDriver> }>)[Symbol.for('one.test.session')]!

// stay above the virtual clock's floating-point display boundary.
const FRAME_MS = 1000 / 60 + 0.0001
const FRAMES = 60
const SAFE_TOP = 80
const row = (chat: string, id: string) => ({ testId: `session-feed-row:${chat}:${id}` })
const bubble = (id: string) => ({ testId: `message-menu:${PHONE_CHAT_SESSION_ID}:${id}` })
const group = (chat: string) => ({ testId: `session-feed-row:activity:after:${chat}:phone-13` })

const referenceFile = `${process.cwd()}/tests/phoneChat.motion.json`

const both = { targets: ['headless', 'web'] } as const
const headless = { targets: ['headless'] } as const
const jump = { role: 'button', name: jumpToLatestButton.label } as const
const fixturePath = '/phone-chat-test'
const stressRow = (seq: number) => `stress-${seq}`
const phoneChatTail = `fleet:seq:${PHONE_CHAT_FLEET.seq}`
const EPSILON = 0.75
// chromium rounds scrollHeight and clientHeight separately.
const scrollTolerance = (app: ChatDriver) => 'page' in app ? 1 : EPSILON

async function withChat(path: string, exercise: (app: ChatDriver) => Promise<void>, height = 874) {
  const app = await driverSession().open({ path, width: 402, height })
  try {
    if (path === fixturePath) {
      if (!('page' in app)) {
        for (let frame = 0; frame < 6 && !globalThis.phoneChatFixture; frame++) {
          await app.clock.advance(FRAME_MS)
        }
      }
      const ready = 'page' in app ? await app.page.evaluate(async () => {
        for (let frame = 0; frame < 30 && !globalThis.phoneChatFixture; frame++) {
          await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()))
        }
        return !!globalThis.phoneChatFixture
      }) : !!globalThis.phoneChatFixture
      if (!ready) {
        const errors = 'page' in app ? app.errors.slice(0, 2).join('\n') : ''
        throw new Error(`The phone chat fixture route did not mount${errors ? `\n${errors}` : ''}`)
      }
    }
    await exercise(app)
  } finally {
    // the native driver must close before another open in the same case.
    if (!('page' in app)) await app.close()
  }
}

function nativeFrame(app: Driver, chat?: string): ChatFrame {
  const frame = readChatFrame(chat, true)
  if (!frame.feed) return frame
  for (const row of frame.rows) {
    const presentation = app.interactions.listRowPresentation({ testId: ROW_PREFIX + row.id })
    row.y += presentation.offset
    row.offset = presentation.offset
    row.clip = presentation.clip
    row.opacity *= presentation.opacity
  }
  const { height } = frame.feed
  frame.rows = frame.rows.filter((row) => row.y + row.height > 0 && row.y < height).sort((a, b) => a.y - b.y)
  return frame
}

async function observe(app: ChatDriver, samples: number | { atEnd: string }, action?: FixtureAction, chat?: string) {
  const count = typeof samples === 'number' ? samples : FRAMES
  const tail = typeof samples === 'number' ? undefined : samples.atEnd
  if ('page' in app) {
    return app.page.evaluate(async (count, action, tail, tolerance, frameMs) => {
      const fixture = globalThis.phoneChatFixture!
      if (action) fixture.act(action)
      const frames: ChatFrame[] = []
      const paint = new MessageChannel()
      const start = performance.now()
      try {
        while (frames.length < count || performance.now() - start < count * frameMs) {
          // rAF callbacks precede ResizeObserver and paint.
          await new Promise<void>((resolve) => {
            paint.port1.onmessage = () => resolve()
            requestAnimationFrame(() => paint.port2.postMessage(null))
          })
          frames.push(fixture.read())
          if (tail && fixture.settledAtEnd(frames, tail, tolerance)) break
        }
      } finally {
        paint.port1.close()
        paint.port2.close()
      }
      return frames
    }, count, action, tail, scrollTolerance(app), FRAME_MS)
  }
  if (action) globalThis.phoneChatFixture!.act(action)
  const frames: ChatFrame[] = []
  for (let i = 0; i < count; i++) {
    await app.clock.advance(FRAME_MS)
    frames.push(nativeFrame(app, chat))
    if (tail && settledAtEnd(frames, tail, EPSILON)) break
  }
  return frames
}

function viewport(frame: ChatFrame, what: string) {
  if (!frame.feed) throw new Error(`${what}: chat viewport was blank`)
  return frame.feed
}

function visibleRow(frame: ChatFrame, id: string, what: string) {
  const feed = viewport(frame, what)
  const value = frame.rows.find((row) => row.id === id && isVisibleInChat(row, feed))
  if (!value) {
    throw new Error(`${what}: ${id} was not visible (rows ${frame.rows.map((row) => row.id).join(', ')})`)
  }
  return value
}

function tailEdge(frame: ChatFrame, id: string, what: string) {
  const row = visibleRow(frame, id, what)
  return row.y + row.height - row.clip
}

function completeFrame(frame: ChatFrame, what: string) {
  const { height, topInset, bottomInset } = viewport(frame, what)
  // sample the transcript between the top chrome and the composer.
  const top = Math.max(118, topInset)
  const end = height - Math.max(150, bottomInset)
  let painted = top
  let gap = 0
  for (const row of frame.rows) {
    if (row.opacity < 0.02 || row.y + row.height - row.clip <= painted || row.y >= end) continue
    gap = Math.max(gap, row.y - painted)
    painted = Math.max(painted, row.y + row.height - row.clip)
  }
  gap = Math.max(gap, end - painted)
  if (gap > 20) throw new Error(`${what}: ${gap.toFixed(1)} pt of the transcript was blank`)
}

function near(actual: number, expected: number, what: string, tolerance = EPSILON) {
  if (!Number.isFinite(actual) || Math.abs(actual - expected) > tolerance) {
    throw new Error(`${what}: expected ${expected.toFixed(2)}, got ${actual.toFixed(2)}`)
  }
}

function stationaryEntry(frames: ChatFrame[], tail: string, what: string) {
  if (!frames.length) throw new Error(`${what}: chat never entered`)
  const settled = frames.at(-1)!
  const viewportAtRest = viewport(settled, what)
  const top = Math.max(118, viewportAtRest.topInset)
  const bottom = viewportAtRest.height - Math.max(150, viewportAtRest.bottomInset)
  const survivors = settled.rows.filter((row) => row.id === tail || (row.y + row.height > top && row.y < bottom))
  for (const [index, frame] of frames.entries()) {
    const tag = `${what}, frame ${index}`
    visibleRow(frame, tail, tag)
    const feed = viewport(frame, tag)
    near(feed.y, viewportAtRest.y, `${tag}, viewport moved`)
    near(feed.width, viewportAtRest.width, `${tag}, viewport width changed`)
    near(feed.height, viewportAtRest.height, `${tag}, viewport resized`)
    for (const expected of survivors) {
      const actual = visibleRow(frame, expected.id, tag)
      near(actual.x, expected.x, `${tag}, ${actual.id} moved horizontally`)
      near(actual.y, expected.y, `${tag}, ${actual.id} moved`)
      near(actual.width, expected.width, `${tag}, ${actual.id} width changed`)
      near(actual.height, expected.height, `${tag}, ${actual.id} resized`)
      near(actual.offset, 0, `${tag}, ${actual.id} projected`)
      near(actual.clip, 0, `${tag}, ${actual.id} clipped`)
    }
  }
}

test('a cold phone chat link paints a full, stationary viewport', async () => {
  await withChat(`/session/${PHONE_CHAT_SESSION_ID}`, async (app) => {
    if ('page' in app) throw new Error('Expected the headless iOS frame driver')
    const frames = [nativeFrame(app, PHONE_CHAT_SESSION_ID), ...await observe(app, 14, undefined, PHONE_CHAT_SESSION_ID)]
    const first = frames.findIndex((frame) => frame.focused)
    if (first < 0 || first > 2) throw new Error(`The cold chat first appeared at frame ${first}`)
    stationaryEntry(frames.slice(first), phoneChatTail, 'cold link')
  })
}, headless)

test('reopening a phone chat keeps its first viewport stationary', async () => {
  await withChat(fixturePath, async (app) => {
    const fixture = globalThis.phoneChatFixture!
    const original = await observe(app, 26, { type: 'open-chat' }, PHONE_CHAT_SESSION_ID)
    visibleRow(original.at(-1)!, phoneChatTail, 'first visit before reopening')
    fixture.act({ type: 'back' })
    const away = await observe(app, 24, undefined, PHONE_CHAT_SESSION_ID)
    if (away.at(-1)!.focused) throw new Error('The chat did not close before reopening')
    const frames = await observe(app, 18, { type: 'open-chat' }, PHONE_CHAT_SESSION_ID)
    const first = frames.findIndex((frame) => frame.focused)
    if (first < 0 || first > 3) throw new Error(`The warm chat first appeared at frame ${first}`)
    stationaryEntry(frames.slice(first), phoneChatTail, 'warm reopen')
  })
}, headless)

test('cold and warm chat entry present a full, stationary viewport as snapshots change', async () => {
  await withChat(fixturePath, async (app) => {
    for (const replaceSnapshot of [false, true]) {
      const frames = await observe(app, 14, { type: 'enter', replaceSnapshot })
      const first = frames.findIndex((frame) => frame.focused || frame.feed)
      const tag = replaceSnapshot ? 'warm entry with a replacement snapshot' : 'cold fixture entry'
      if (first < 0 || first > 3) throw new Error(`${tag}: the chat first appeared at frame ${first}`)
      const opened = frames.slice(first)
      for (const [index, frame] of opened.entries()) completeFrame(frame, `${tag}, frame ${index + first}`)
      stationaryEntry(opened, stressRow(LAST_MESSAGE + Number(replaceSnapshot)), tag)
      const away = (await observe(app, 3, { type: 'leave' })).at(-1)!
      if (away.feed) throw new Error(`${tag}: the feed did not close`)
    }
  })
}, both)

test('returning to a phone chat applies the rows written while away without motion', async () => {
  await withChat(fixturePath, async (app) => {
    // the chat paints its local window, then the rows written while it was away sync in
    const frames = [...await observe(app, 4, { type: 'enter' }), ...await observe(app, 30, { type: 'catch-up' })]
    const tail = stressRow(LAST_MESSAGE + FIXTURE_COMMANDS.length + 1)
    for (const [index, frame] of frames.entries()) {
      for (const row of frame.rows) {
        near(row.offset, 0, `return, frame ${index}, ${row.id} projected`)
        near(row.clip, 0, `return, frame ${index}, ${row.id} clipped`)
      }
    }
    const caughtUp = frames.findIndex((frame) => frame.rows.some((row) => row.id === tail))
    if (caughtUp < 0) throw new Error('The rows written while away never appeared')
    stationaryEntry(frames.slice(caughtUp), tail, 'return after new rows')
  })
}, headless)

const DRAG_STEP = 92
const DRAG_STEPS = 6
const HISTORY_EDGE = 24

async function pullToHistory(app: ChatDriver, from: ChatFrame) {
  const { y } = viewport(from, 'before scrolling')
  const start = { x: 190, y: y + 128 }
  const samples = [from]
  let finger = start
  const release = async () => {
    if (!('page' in app)) await app.interactions.touch([{ ...finger, pointerId: 1, phase: 'cancel', atMs: 0 }])
  }
  for (let i = 0; i < DRAG_STEPS * 3; i++) {
    const { scroll, minScroll } = viewport(samples.at(-1)!, 'scrolling toward history')
    const distance = scroll - minScroll
    if (distance <= HISTORY_EDGE) break
    if ('page' in app) {
      await app.page.mouse.wheel(start.x, y + 320, -DRAG_STEP)
      samples.push((await observe(app, 1))[0]!)
    } else {
      if (i % DRAG_STEPS === 0) {
        if (i > 0) await release()
        finger = start
        await app.interactions.touch([{ ...finger, pointerId: 1, phase: 'down', atMs: 0 }])
      }
      finger = { x: start.x, y: finger.y + Math.min(distance, DRAG_STEP) }
      await app.interactions.touch([
        { ...finger, pointerId: 1, phase: 'move', atMs: FRAME_MS },
      ])
      samples.push(nativeFrame(app))
    }
  }
  for (let i = 1; i < samples.length; i++) {
    const tag = `upward scroll, frame ${i}`
    const current = samples[i]!
    const previous = samples[i - 1]!
    completeFrame(current, tag)
    if (current.mounted >= 100) throw new Error(`${tag}: mounted ${current.mounted} rows`)
    const old = previous.rows.find((row) => row.y < 380 && row.y + row.height - row.clip > 118)
    const next = current.rows.find((row) => row.id === old?.id)
    if (!old || !next) throw new Error(`${tag}: ${old?.id ?? 'the previous visible row'} disappeared during a ${DRAG_STEP} pt input`)
    const travel = next.y - old.y
    if (travel < -1 || travel > DRAG_STEP + 35) throw new Error(`${tag}: ${old.id} moved ${travel.toFixed(1)} pt`)
  }
  const last = samples.at(-1)!
  const { scroll, minScroll } = viewport(last, 'after scroll')
  if (scroll - minScroll > HISTORY_EDGE || viewport(from, 'before scroll').scroll - scroll < 360) {
    throw new Error(`The gesture did not reach scrollback: ${samples.map((frame) => Math.round(frame.feed!.scroll)).join(' → ')}`)
  }
  return release
}

const requestedPages = (app: ChatDriver) => 'page' in app
  ? app.page.evaluate(() => globalThis.phoneChatFixture!.requestedPages())
  : globalThis.phoneChatFixture!.requestedPages()

function stationarySurvivor(frames: ChatFrame[], before: ChatFrame, what: string) {
  const feed = viewport(before, what)
  const survivor = before.rows.find((row) => isVisibleInChat(row, feed))
  if (!survivor) throw new Error(`${what}: no measured visible survivor`)
  for (const [i, frame] of frames.entries()) {
    const tag = `${what}, frame ${i + 1}`
    completeFrame(frame, tag)
    const after = visibleRow(frame, survivor.id, tag)
    near(after.y, survivor.y, `${tag}, ${survivor.id} moved`)
    near(after.height, survivor.height, `${tag}, ${survivor.id} resized`)
    near(after.offset, 0, `${tag}, ${survivor.id} projected`)
  }
}

function checkScrollEnd(app: ChatDriver, frames: ChatFrame[], tail: string, what: string) {
  for (const [i, frame] of frames.entries()) completeFrame(frame, `${what}, frame ${i + 1}`)
  const latest = frames.at(-1)!
  const { scroll, maxScroll } = viewport(latest, what)
  near(scroll, maxScroll, `${what} reached the scroll end`, scrollTolerance(app))
  if (!settledAtEnd(frames, tail, scrollTolerance(app))) throw new Error(`${what} did not settle at the end with ${tail} visible`)
  return latest
}

test('fast scrollback anchors the first measured row across asynchronous pages and a live append', async () => {
  await withChat(fixturePath, async (app) => {
    const opened = (await observe(app, 8, { type: 'enter' })).at(-1)!
    const endEdge = tailEdge(opened, stressRow(LAST_MESSAGE), 'opening at the end')
    for (let page = 1; page <= 2; page++) {
      const from = (await observe(app, 5, { type: 'seek', offset: 700 })).at(-1)!
      const release = await pullToHistory(app, from)
      const inFlight = await observe(app, 3)
      const offset = viewport(inFlight.at(-1)!, 'requesting history').scroll
      near(await requestedPages(app), page, `history request count at offset ${offset.toFixed(1)}`, 0)
      for (const frame of inFlight) completeFrame(frame, `page ${page} in flight`)
      const atRequest = inFlight.at(-1)!
      const arrived = await observe(app, 8, { type: 'page', alsoAppend: page === 2 })
      stationarySurvivor(arrived, atRequest, `page ${page} arrived`)
      if (viewport(arrived.at(-1)!, 'after page').scroll - viewport(atRequest, 'before page').scroll < 600) {
        throw new Error(`Page ${page} never changed the scroll origin`)
      }
      await release()
    }
    const before = (await observe(app, 5)).at(-1)!
    stationarySurvivor(await observe(app, 8, { type: 'append' }), before, 'append below the reader')
    near(await app.count(jump), 1, 'Jump to Latest while reading history', 0)
    await app.tap(jump)
    const soughtTail = stressRow(LAST_MESSAGE + 2)
    const latest = checkScrollEnd(app, await observe(app, { atEnd: soughtTail }), soughtTail, 'Jump to Latest')
    near(tailEdge(latest, soughtTail, 'Jump to Latest'), endEdge, 'Jump to Latest reached the end', scrollTolerance(app))
    near(await app.count(jump), 0, 'Jump to Latest after reaching the end', 0)
    const nextTail = stressRow(LAST_MESSAGE + 3)
    checkScrollEnd(app, await observe(app, { atEnd: nextTail }, { type: 'append' }), nextTail, 'Append after Jump to Latest')
  })
}, both)

test('sending from deep in history settles at the end with the sent message in one move', async () => {
  await withChat(fixturePath, async (app) => {
    await observe(app, 8, { type: 'enter' })
    await observe(app, 5, { type: 'seek', offset: 1400 })
    // the reader's own scroll leaves the end, as a drag through history does
    if ('page' in app) await app.page.mouse.wheel(190, 400, -120)
    else {
      await app.interactions.touch([{ x: 190, y: 400, pointerId: 1, phase: 'down', atMs: 0 }])
      for (let step = 1; step <= 6; step++) {
        await app.interactions.touch([{ x: 190, y: 400 + step * 20, pointerId: 1, phase: 'move', atMs: FRAME_MS }])
      }
      await app.interactions.touch([{ x: 190, y: 520, pointerId: 1, phase: 'up', atMs: FRAME_MS }])
    }
    const reading = (await observe(app, FRAMES)).at(-1)!
    if (viewport(reading, 'reading history').maxScroll - viewport(reading, 'reading history').scroll < 2000) {
      throw new Error('Expected the reader far above the end before sending')
    }
    near(await app.count(jump), 1, 'Jump to Latest while reading history before the send', 0)
    const sent = stressRow(LAST_MESSAGE + 1)
    checkScrollEnd(app, await observe(app, { atEnd: sent }, { type: 'send' }), sent, 'Send from history')
  })
}, headless)

test('an arriving command moves the messages above it smoothly and holds the tail', async () => {
  for (const active of [true, false]) {
    await withChat(fixturePath, async (app) => {
      const before = (await observe(app, 38, { type: 'enter', active })).at(-1)!
      const arriving = await observe(app, 42, { type: 'insert-command' })
      const above = stressRow(LAST_MESSAGE - 1)
      const tail = stressRow(LAST_MESSAGE)
      const top = visibleRow(before, above, 'before command').y
      const bottom = visibleRow(before, tail, 'before command').y
      const command = `activity:after:${above}`
      const measured = arriving[0]!.rows.find((row) => row.id === command)
      if (!measured) throw new Error('The command missed its first layout')
      near(measured.height, visibleRow(arriving.at(-1)!, command, 'settled command').height, 'first measured command height')
      const travel = top - visibleRow(arriving.at(-1)!, above, 'after command').y
      if (travel < 20) throw new Error('The command did not open between the two messages')
      let previous = top
      for (const frame of arriving) {
        const current = visibleRow(frame, above, 'command arrival').y
        const step = previous - current
        if (step < -EPSILON || (active && step > travel * 0.35)) throw new Error(`Command arrival moved a message ${step.toFixed(1)} pt in a frame over ${travel.toFixed(1)} pt of travel`)
        near(visibleRow(frame, tail, 'command arrival').y, bottom, 'tail during command arrival')
        const { scroll, maxScroll } = viewport(frame, 'command arrival')
        near(scroll, maxScroll, 'followed edge during command arrival')
        previous = current
      }
    })
  }
}, headless)

test('streamed growth retargets from its painted extent and stays at the end', async () => {
  await withChat(fixturePath, async (app) => {
    await observe(app, 8, { type: 'enter' })
    const text = 'The streamed response starts with this single line.'
    const id = `assistant:${PHONE_CHAT_STRESS_REPLY_SEQ}`
    const first = (await observe(app, 34, { type: 'stream', text })).at(-1)!
    const initial = visibleRow(first, id, 'first streamed chunk')
    const initialExtent = initial.height - initial.clip
    const second = `${text}\n\nAn intermediate paragraph with enough words to wrap on the phone. The transcript keeps arriving.\n\nA third paragraph.`
    const third = `${second}\n\nThe final paragraph arrives while the previous resize is moving. There should be no step back to the old height.\n\nThe end.`
    const growing = await observe(app, 8, { type: 'stream', text: second })
    const mid = visibleRow(growing.at(-1)!, id, 'before the interrupted resize')
    if (mid.height - mid.clip <= initialExtent + 1 || mid.clip <= 1) {
      throw new Error('The first resize was not in flight when the final chunk arrived')
    }
    const resizing = [...growing, ...await observe(app, 42, { type: 'stream', text: third })]
    const extents = resizing.map((frame, index) => {
      const tag = `streaming, frame ${index + 1}`
      completeFrame(frame, tag)
      const row = visibleRow(frame, id, tag)
      return row.height - row.clip
    })
    const last = resizing.at(-1)!
    const final = visibleRow(last, id, 'final streamed chunk')
    const finalExtent = final.height - final.clip
    const growth = finalExtent - initialExtent
    if (growth < 60) throw new Error(`The streamed row only grew by ${growth.toFixed(1)} pt`)
    const between = new Set(extents.filter((height) => height > initialExtent + 1 && height < finalExtent - 1).map(Math.round))
    if (between.size < 4) throw new Error(`Stream resize skipped its intermediate heights: ${extents.map(Math.round).join(' ')}`)
    const path = [initialExtent, ...extents]
    for (let i = 1; i < path.length; i++) {
      const step = path[i]! - path[i - 1]!
      if (step < -5 || step > growth * 0.55) throw new Error(`Stream resize jumped ${step.toFixed(1)} pt at frame ${i}`)
    }
    near(final.clip, 0, 'settled streaming row clip')
    near(final.y + finalExtent, initial.y + initialExtent, 'streaming kept the tail in place')
    const { scroll, maxScroll } = viewport(last, 'after streaming')
    near(scroll, maxScroll, 'streaming kept following the scroll end')
    near(await app.count(jump), 0, 'streaming did not leave history navigation showing', 0)
  })
}, both)

function readDisclosure(testId: string, command: string) {
  const group = document.querySelector(`[data-testid="${testId}"]`)
  const header = group?.querySelector('[aria-expanded]')
  return {
    name: header?.getAttribute('aria-label'),
    expanded: header?.getAttribute('aria-expanded') === 'true',
    includesCommand: group?.textContent?.includes(command) ?? false,
  }
}

test('reopening a collapsing disclosure retains its commands while a reply arrives', async () => {
  await withChat(fixturePath, async (app) => {
    const id = `activity:after:${stressRow(LAST_MESSAGE)}`
    const testId = ROW_PREFIX + id
    const command = FIXTURE_COMMANDS[0]!
    const disclosure = () => 'page' in app
      ? app.page.evaluate(readDisclosure, testId, command)
      : readDisclosure(testId, command)
    const pressHeader = async () => {
      const { name } = await disclosure()
      if (!name) throw new Error('The command-group header was missing')
      const header = { role: 'button', name }
      if ('page' in app) await app.tap(header)
      else await pressRow(app, header, { x: 26, y: 16 })
    }
    let started = (await observe(app, 10, { type: 'enter', withCommands: true })).at(-1)!
    if (!(await disclosure()).expanded) {
      await pressHeader()
      started = (await observe(app, 48)).at(-1)!
    }
    if (!(await disclosure()).includesCommand) throw new Error('The open group was missing its command')
    const open = visibleRow(started, id, 'open command group')
    await pressHeader()
    const closing = (await observe(app, 3, { type: 'stream', text: 'The next reply arrived during the collapse.' })).at(-1)!
    const partial = visibleRow(closing, id, 'collapsing command group')
    const extent = partial.height - partial.clip
    if (extent >= open.height - 1 || extent <= 25) throw new Error(`The group skipped its closing frames at ${extent.toFixed(1)} pt`)
    const collapsed = await disclosure()
    if (collapsed.expanded || !collapsed.includesCommand) throw new Error('The closing group must retain its command')
    await pressHeader()
    const reopened = (await observe(app, 54)).at(-1)!
    const row = visibleRow(reopened, id, 'reopened command group')
    near(row.height - row.clip, open.height, 'reopening restored the disclosed extent')
    if (!(await disclosure()).includesCommand) throw new Error('The old closing run removed the reopened command')
    visibleRow(reopened, `assistant:${PHONE_CHAT_STRESS_REPLY_SEQ}`, 'reply delivered during disclosure')
  })
}, both)

async function pressRow(app: Driver, press: Selector, at: Point) {
  const target = await app.interactions.bounds(press)
  const top = Math.max(target.y, SAFE_TOP)
  const point = { x: target.x + at.x, y: top + at.y }
  if (point.y >= target.y + target.height) throw new Error(`${JSON.stringify(press)} is off the screen at ${target.y}`)
  await app.interactions.touch([
    { pointerId: 1, phase: 'down', atMs: 0, ...point },
    { pointerId: 1, phase: 'up', atMs: 60, ...point },
  ])
}

async function toggle(
  app: Driver,
  press: Selector,
  at: Point,
  measure: () => Promise<number>,
  nativeList = false,
): Promise<Trace> {
  const from = Math.round((await measure()) * 10) / 10
  await pressRow(app, press, at)
  // the list's first measurement commit can precede native presentation.
  if (nativeList) await app.clock.advance(FRAME_MS)
  const frames: number[] = []
  for (let frame = 0; frame < FRAMES; frame++) {
    await app.clock.advance(FRAME_MS)
    frames.push(Math.round((await measure()) * 10) / 10)
  }
  const to = frames.at(-1)!
  const settleFrame = frames.findIndex((_, index) => frames.slice(index).every((position) => Math.abs(position - to) <= 0.5))
  return { from, to, settleFrame, frames }
}

function motionFailure(trace: Trace, maxStep: number): string | undefined {
  const travel = Math.abs(trace.to - trace.from)
  const path = [trace.from, ...trace.frames]
  const jump = Math.max(...trace.frames.map((position, index) => Math.abs(position - path[index]!)))
  const low = Math.min(trace.from, trace.to) + 0.5
  const high = Math.max(trace.from, trace.to) - 0.5
  const between = new Set(trace.frames.filter((position) => position > low && position < high)).size
  if (travel < 20 || between < 6 || jump > travel * maxStep || trace.settleFrame >= FRAMES - 3) {
    return `moved ${travel.toFixed(1)} pt through ${between} intermediate positions, with a ${jump.toFixed(1)} pt jump and settled at frame ${trace.settleFrame}\n    ${path.join(' ')}`
  }
}

test('the phone chat rows open, close and collapse with motion', async () => {
  const reference: Record<string, Pick<Trace, 'from' | 'to' | 'settleFrame'>> = JSON.parse(readFileSync(referenceFile, 'utf8'))
  const failures: string[] = []
  const open = (chat: string, exercise: (app: Driver) => Promise<void>) =>
    withChat(`/session/${chat}`, async (app) => {
      if ('page' in app) throw new Error('Expected the headless iOS frame driver')
      // the fixture keeps spinners turning, so the whole screen never settles.
      await app.clock.advance(3000)
      await exercise(app)
    }, 1800)
  const disclosure = async (
    app: Driver,
    name: string,
    press: Selector,
    group: Selector,
    next?: Selector,
  ) => {
    if (next) {
      const below = await app.interactions.bounds(next)
      const header = await app.interactions.bounds(group)
      if (below.y <= header.y) throw new Error(`Expected a row below ${name}`)
    }
    const measure = async () =>
      (await app.interactions.bounds(group)).height - app.interactions.listRowPresentation(group).clip
    const first = await toggle(app, press, { x: 26, y: 16 }, measure, true)
    const second = await toggle(app, press, { x: 26, y: 16 }, measure, true)
    for (const [phase, trace] of [['first tap', first], ['second tap', second]] as const) {
      const failure = motionFailure(trace, 0.55)
      if (failure) failures.push(`${name} ${phase}: ${failure}`)
    }
    if (Math.abs(second.to - first.from) > 0.5) {
      failures.push(`${name} returned to ${second.to} pt, expected ${first.from} pt`)
    }
  }

  await open(PHONE_CHAT_SESSION_ID, async (app) => {
    for (const [name, id] of [["person's message", 'phone-13'], ['agent-started first message', 'phone-1']] as const) {
      if (id === 'phone-1') {
        await app.interactions.touch([
          { x: 200, y: 240, pointerId: 1, phase: 'down', atMs: 0 },
          { x: 200, y: 790, pointerId: 1, phase: 'move', atMs: 300 },
          { x: 200, y: 790, pointerId: 1, phase: 'cancel', atMs: 310 },
        ])
        await app.clock.advance(FRAME_MS)
      }
      for (const phase of ['pressed', 'pressed again']) {
        const key = `${name} ${phase}`
        const actual = await toggle(app, bubble(id), { x: 24, y: 14 }, async () =>
          (await app.interactions.bounds(row(PHONE_CHAT_SESSION_ID, id))).height)
        const expected = reference[key]!
        const failure = motionFailure(actual, 0.3)
        if (failure) failures.push(`${key}: ${failure}`)
        const travel = actual.to - actual.from
        const expectedTravel = expected.to - expected.from
        if (Math.abs(travel - expectedTravel) > 1 || Math.abs(actual.settleFrame - expected.settleFrame) > 3) {
          failures.push(`${key}: ${travel.toFixed(1)} pt at frame ${actual.settleFrame}, expected ${expectedTravel.toFixed(1)} pt at frame ${expected.settleFrame}`)
        }
        await app.clock.advance(1000)
      }
    }
    const middle = group(PHONE_CHAT_SESSION_ID)
    await disclosure(app, 'command group in the middle', middle, middle, row(PHONE_CHAT_SESSION_ID, 'phone-16'))
    const fleet = phoneChatTail
    if (await app.count(jump)) {
      await app.tap(jump)
      await observe(app, { atEnd: fleet }, undefined, PHONE_CHAT_SESSION_ID)
    }
    await disclosure(
      app, 'fleet message chip', { role: 'button', name: 'Messaged fixture-review' },
      { testId: ROW_PREFIX + fleet },
    )
  })
  await open(PHONE_CHAT_TAIL_ID, async (app) => {
    const tail = group(PHONE_CHAT_TAIL_ID)
    await disclosure(app, 'command group at the end', tail, tail)
  })
  await open(PHONE_CHAT_LIVE_ID, async (app) => {
    const live = group(PHONE_CHAT_LIVE_ID)
    await disclosure(app, 'command group above a streaming reply', live, live, { text: PHONE_CHAT_DRAFT.text })
  })
  if (failures.length) throw new Error(`the phone's chat rows lost their motion\n${failures.join('\n')}`)
}, headless)

test('collapsing a message that pushed the end away returns to it and hides Jump to Latest', async () => {
  await withChat(`/session/${PHONE_CHAT_SESSION_ID}`, async (app) => {
    if ('page' in app) throw new Error('Expected the headless iOS frame driver')
    await app.clock.advance(3000)
    const settle = async () => {
      for (let frame = 0; frame < FRAMES; frame++) await app.clock.advance(FRAME_MS)
      return nativeFrame(app, PHONE_CHAT_SESSION_ID).feed!
    }
    const start = await settle()
    near(start.scroll, start.maxScroll, 'at the end before expanding')
    await pressRow(app, bubble('phone-13'), { x: 24, y: 14 })
    const expanded = await settle()
    if (expanded.maxScroll - expanded.scroll < 20) throw new Error('expanding the message should push the end out of view')
    near(await app.count(jump), 1, 'Jump to Latest while the end is out of view', 0)
    await pressRow(app, bubble('phone-13'), { x: 24, y: 14 })
    const collapsed = await settle()
    near(collapsed.scroll, collapsed.maxScroll, 'back at the end after collapsing')
    near(await app.count(jump), 0, 'Jump to Latest after collapsing back to the end', 0)
  }, 1150)
}, headless)
