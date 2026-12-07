import { expect, open, test, type TestApp } from 'one/test'

const chat = '/session/s-overview'
const draftId = 'mobile-composer-input'
const both = { targets: ['headless', 'ios'] } as const
const ios = { targets: ['ios'] } as const

async function filledDraft(app: TestApp, draft: string) {
  const input = app.getByTestId(draftId)
  await input.fill(draft)
  await app.clock.settle()
  const state = await app.native(draftId)
  expect(state.element?.focused).toBe(true)
  expect(state.keyboardFrame !== null).toBe(true)
  return input
}

test(
  'swiping the composer card back and draft text forward switches chats',
  async () => {
    const app = await open(chat)
    await app.swipe({ x: 8, y: 380 }, { x: 370, y: 380 }, { durationMs: 290 })
    await app.clock.settle()
    await app.getByTestId('overview-row:s-auth-review').tap()
    await app.clock.settle()
    await expect(app.getByTestId('focused-chat:s-auth-review')).toExist()
    const card = app.getByTestId('mobile-composer-card')
    await app.swipe({ locator: card, x: 75, y: 12 }, { locator: card, x: 255, y: 12 })
    await app.clock.settle()
    expect((await app.native()).route).toBe('/session/s-auth-review')
    await expect(app.getByTestId('focused-chat:s-overview')).toExist()
    const text = app.getByTestId(draftId)
    await app.swipe({ locator: text, x: 230, y: 20 }, { locator: text, x: 75, y: 20 })
    await app.clock.settle()
    await expect(app.getByTestId('focused-chat:s-auth-review')).toExist()
  },
  ios,
)

for (const draft of ['', 'Short draft']) {
  test(
    `pulling down from ${draft ? 'a short' : 'an empty'} draft minimizes the composer`,
    async () => {
      const app = await open(chat)
      const input = await filledDraft(app, draft)
      const previous = (await app.events()).length
      await app.touch([
        { phase: 'down', atMs: 0, point: { locator: input, x: 24, y: 16 } },
        ...Array.from({ length: 15 }, (_, index) => ({
          phase: 'move' as const,
          atMs: 20 * (index + 1),
          point: { locator: input, x: 24, y: 16 + 10 * (index + 1) },
        })),
        { phase: 'up', atMs: 320, point: { locator: input, x: 24, y: 166 } },
      ])
      await app.clock.settle()
      const state = await app.native(draftId)
      expect(state.element?.focused).toBe(false)
      expect(state.keyboardFrame).toBe(null)
      expect(
        (await app.events()).slice(previous).filter(({ type }) => type === 'haptic'),
      ).toEqual([{ type: 'haptic', kind: 'impact' }])
    },
    both,
  )
}

test(
  'tapping draft text focuses it and positions the caret',
  async () => {
    const app = await open(chat)
    const input = await filledDraft(app, 'A quiet draft')
    await app.touch([
      { phase: 'down', atMs: 0, point: { locator: input, x: 18, y: 20 } },
      { phase: 'up', atMs: 80, point: { locator: input, x: 18, y: 20 } },
    ])
    await app.clock.settle()
    const state = await app.native(draftId)
    expect(state.element?.focused).toBe(true)
    const selection = state.element?.selection
    expect(selection?.start).toBe(selection?.end)
    expect((selection?.start ?? 13) < 13).toBe(true)
  },
  ios,
)

test(
  'double tapping a word selects it and presents the edit menu',
  async () => {
    const app = await open(chat)
    const input = await filledDraft(app, 'A quiet draft')
    await app.doubleTap({ locator: input, x: 32, y: 20 })
    await app.clock.settle()
    const state = await app.native(draftId)
    expect(state.element?.selection?.start).toBe(2)
    expect(state.element?.selection?.end).toBe(7)
    expect(state.menu?.items.includes('Copy')).toBe(true)
  },
  ios,
)

for (const [part, id, x] of [
  ['controls', 'mobile-composer-controls', 20],
  ['card', 'mobile-composer-card', 18],
] as const) {
  test(
    `pulling down on the ${part} minimizes the composer with the keyboard up`,
    async () => {
      const app = await open(chat)
      await filledDraft(app, '')
      const locator = app.getByTestId(id)
      await app.drag({ locator, x, y: 16 }, { locator, x, y: 166 })
      await app.clock.settle()
      const state = await app.native(draftId)
      expect(state.element?.focused).toBe(false)
      expect(state.keyboardFrame).toBe(null)
    },
    both,
  )
}

const longDraft = Array.from({ length: 15 }, (_, i) => `Line ${i + 1} of the draft`).join(
  '\n',
)

async function draftScroll(app: TestApp) {
  const state = await app.native(draftId)
  expect(state.element?.focused).toBe(true)
  expect(state.keyboardFrame !== null).toBe(true)
  const y = state.element?.scrollOffset?.y
  if (y === undefined) throw new Error('Expected a scrollable draft')
  return y
}

test(
  'a long draft scrolls both ways while the keyboard stays open',
  async () => {
    const app = await open(chat)
    const locator = await filledDraft(app, longDraft)
    const before = await draftScroll(app)
    await app.drag(
      { locator, x: 65, y: 42 },
      { locator, x: 65, y: 96 },
      { durationMs: 260 },
    )
    await app.clock.settle()
    const higherInDraft = await draftScroll(app)
    expect(higherInDraft < before).toBe(true)
    await app.drag(
      { locator, x: 65, y: 96 },
      { locator, x: 65, y: 40 },
      { durationMs: 260 },
    )
    await app.clock.settle()
    expect((await draftScroll(app)) > higherInDraft).toBe(true)
  },
  ios,
)

test(
  'a downward drag at the top of a long draft minimizes the composer',
  async () => {
    const app = await open(chat)
    const locator = await filledDraft(app, longDraft.split('\n').slice(0, 9).join('\n'))
    await app.drag(
      { locator, x: 65, y: 42 },
      { locator, x: 65, y: 141 },
      { durationMs: 260 },
    )
    await app.clock.settle()
    expect(await draftScroll(app)).toBe(0)
    await app.drag({ locator, x: 65, y: 35 }, { locator, x: 65, y: 185 })
    await app.clock.settle()
    expect((await app.native()).keyboardFrame).toBe(null)
    expect((await app.native(draftId)).element?.focused).toBe(false)
  },
  ios,
)

test(
  'long press and dragging a selection handle extends the selected text',
  async () => {
    const app = await open(chat)
    const locator = await filledDraft(app, 'A quiet draft with words')
    await app.longPress({ locator, x: 32, y: 20 })
    await app.clock.settle()
    expect((await app.native(draftId)).element?.focused).toBe(true)
    await app.doubleTap({ locator, x: 32, y: 20 })
    await app.clock.settle()
    const before = (await app.native(draftId)).element?.selection
    if (!before || before.start === before.end || before.rects.length < 2)
      throw new Error('Expected a visible text selection')
    const [leading, trailing] = before.rects.slice(-2)
    const dismiss = { x: trailing.x, y: trailing.y + trailing.height + 5 }
    await app.touch([
      { phase: 'down', atMs: 0, point: dismiss },
      { phase: 'up', atMs: 75, point: dismiss },
    ])
    await app.clock.settle()
    const selected = await app.native(draftId)
    expect(selected.menu).toBe(null)
    expect(selected.element?.selection?.start).toBe(before.start)
    expect(selected.element?.selection?.end).toBe(before.end)
    const handle = { x: leading.x, y: leading.y - 5 }
    await app.drag(handle, { ...handle, x: handle.x - 36 }, { durationMs: 260 })
    await app.clock.settle()
    const after = (await app.native(draftId)).element?.selection
    expect(after?.start).toBe(0)
    expect(after?.end).toBe(before.end)
  },
  ios,
)

for (const x of [8, 138]) {
  test(
    `swiping from the ${x === 8 ? 'edge' : 'middle'} of the feed returns to Chats`,
    async () => {
      const app = await open(chat)
      await expect(app.getByTestId('session-feed-row:s-overview:question-next')).toExist()
      await app.swipe({ x, y: 310 }, { x: 380, y: 310 }, { durationMs: 190 })
      await app.clock.settle()
      expect((await app.native()).route).toBe('/')
      await expect(app.getByTestId('mobile-overview-screen')).toExist()
    },
    ios,
  )
}

const overviewRow = 'overview-row:s-overview'
const chatsList = 'overview-admin-list'

test(
  'tapping a Chats row opens its session',
  async () => {
    const app = await open('/')
    await app.getByTestId(overviewRow).tap()
    await app.clock.settle()
    expect((await app.native()).route).toBe(chat)
    await expect(app.getByTestId('session-feed-row:s-overview:question-next')).toExist()
  },
  ios,
)

test(
  'Chats row scrolling stays silent and a press requests feedback',
  async () => {
    const app = await open('/')
    const row = app.getByTestId(overviewRow)
    const original = (await app.native(chatsList)).element?.scrollOffset?.y
    const start = (await app.events()).length
    const point = { locator: row, x: 50, y: 20 }
    await app.swipe(point, { ...point, y: -115 })
    await app.clock.settle()
    const scrolled = (await app.native(chatsList)).element?.scrollOffset?.y
    expect(
      typeof original === 'number' && typeof scrolled === 'number' && scrolled > original,
    ).toBe(true)
    expect(
      (await app.events()).slice(start).filter(({ type }) => type === 'haptic'),
    ).toEqual([])
    const list = app.getByTestId(chatsList)
    await app.swipe({ locator: list, x: 50, y: 170 }, { locator: list, x: 50, y: 345 })
    await app.clock.settle()
    const beforeTap = (await app.events()).length
    await row.tap()
    await app.clock.settle()
    expect(
      (await app.events()).slice(beforeTap).filter(({ type }) => type === 'haptic')
        .length,
    ).toBe(1)
    expect((await app.native()).route).toBe(chat)
  },
  ios,
)

test(
  'long pressing a Chats row presents its actions',
  async () => {
    const app = await open('/')
    await app.longPress({ locator: app.getByTestId(overviewRow), x: 60, y: 20 })
    await app.clock.settle()
    const state = await app.native()
    expect(state.route).toBe('/')
    expect((state.menu?.items.length ?? 0) > 0).toBe(true)
    await app.touch([
      { phase: 'down', atMs: 0, point: { x: 20, y: 80 } },
      { phase: 'up', atMs: 80, point: { x: 20, y: 80 } },
    ])
    await app.clock.settle()
    expect((await app.native()).menu).toBe(null)
  },
  ios,
)

test(
  'pulling down a floating share docks it and leaves Feed navigation usable',
  async () => {
    const app = await open('/feed')
    const card = app.getByTestId('feed-card:share:fixture-share-chart')
    await card.tap()
    await app.clock.settle()
    const pip = app.getByTestId('share-file-pip:fixture-share-chart')
    await expect(pip).toExist()
    const dockClose = app.getByRole('button', { name: 'Close shared file' })
    await expect(dockClose).toHaveCount(0)
    await app.drag({ locator: pip, x: 80, y: 22 }, { locator: pip, x: 80, y: 252 })
    await app.clock.settle()
    await expect(dockClose).toExist()
    await expect(app.getByTestId('feed-list')).toExist()
    expect((await app.native()).route).toBe('/feed')
    await dockClose.tap()
    await app.clock.settle()
  },
  ios,
)

test(
  'swiping a Chats row reveals its Voice and Close actions',
  async () => {
    const app = await open('/')
    const locator = app.getByTestId('overview-row:s-overview-scale-10')
    await app.swipe(
      { locator, x: 290, y: 20 },
      { locator, x: 152, y: 20 },
      { durationMs: 220 },
    )
    await app.clock.settle()
    expect((await app.native()).route).toBe('/')
    await expect(app.getByRole('button', { name: 'Voice' })).toExist()
    await expect(app.getByRole('button', { name: 'Close' })).toExist()
    await app.touch([
      { phase: 'down', atMs: 0, point: { x: 20, y: 100 } },
      { phase: 'up', atMs: 80, point: { x: 20, y: 100 } },
    ])
    await app.clock.settle()
  },
  ios,
)
