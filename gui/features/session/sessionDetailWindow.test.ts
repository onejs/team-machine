import { expect, test } from 'bun:test'
import { SessionDetailWindow } from './sessionDetailWindow'
import { fakeSession } from '../tm/testRows'

function windowWithClock() {
  let now = 0
  let callback: (() => void) | undefined
  let deadline = Infinity
  const window = new SessionDetailWindow(10, {
    now: () => now,
    schedule: (fn, delay) => {
      callback = fn
      deadline = now + delay
      return 1 as unknown as ReturnType<typeof setTimeout>
    },
    cancel: () => { callback = undefined; deadline = Infinity },
  })
  return {
    window,
    advance(time: number) {
      now = time
      if (now >= deadline) callback?.()
    },
  }
}

test('a row leaving the viewport remains briefly, then unsubscribes', () => {
  const { window, advance } = windowWithClock()
  const board = Symbol()
  window.setOwner(board, ['a', 'b'])
  window.setOwner(board, ['c', 'b'])
  expect(window.getSnapshot()).toEqual(['a', 'b', 'c'])
  advance(9)
  expect(window.getSnapshot()).toEqual(['a', 'b', 'c'])
  advance(10)
  expect(window.getSnapshot()).toEqual(['b', 'c'])
})

test('returning to a row cancels its expiry; another owner keeps it live', () => {
  const { window, advance } = windowWithClock()
  const board = Symbol(), selected = Symbol()
  window.setOwner(board, ['a'])
  window.setOwner(board, ['b'])
  advance(9)
  window.setOwner(board, ['a'])
  window.setOwner(selected, ['a'])
  window.setOwner(board, [])
  advance(100)
  expect(window.getSnapshot()).toEqual(['a'])
  window.setOwner(selected, [])
  advance(110)
  expect(window.getSnapshot()).toEqual([])
})

test('scroll updates do not extend old rows or publish identical sets', () => {
  const { window, advance } = windowWithClock()
  const board = Symbol()
  let changes = 0
  window.subscribe(() => changes++)
  window.setOwner(board, ['a', 'b'])
  const snapshot = window.getSnapshot()
  window.setOwner(board, ['b', 'a', 'a'])
  expect(window.getSnapshot()).toBe(snapshot)
  expect(changes).toBe(1)
  window.setOwner(board, ['b'])
  advance(5)
  window.setOwner(board, ['c'])
  advance(10)
  expect(window.getSnapshot()).toEqual(['b', 'c'])
  advance(15)
  expect(window.getSnapshot()).toEqual(['c'])
})

test('point arrivals publish together and scroll membership preserves existing detail rows', async () => {
  const { window } = windowWithClock()
  const owner = Symbol()
  window.setOwner(owner, ['a', 'b'])
  let changes = 0
  window.subscribeDetails(() => changes++)
  const a = fakeSession('a'), b = fakeSession('b')
  window.setDetail('a', a)
  window.setDetail('b', b)
  await Promise.resolve()
  expect(window.getDetailsSnapshot()).toEqual([a, b])
  expect(changes).toBe(1)
  const rows = window.getDetailsSnapshot()
  window.setOwner(owner, ['b', 'c'])
  window.setDetail('a', { ...a, pid: a.pid + 1 })
  expect(window.getDetailsSnapshot()).toBe(rows)
  expect(changes).toBe(1)
})

test('expiry releases detail rows and late arrivals cannot retain expired sessions', async () => {
  const { window, advance } = windowWithClock()
  const owner = Symbol()
  const a = fakeSession('a'), b = fakeSession('b')
  window.setOwner(owner, ['a', 'b'])
  window.setDetail('a', a)
  window.setDetail('b', b)
  await Promise.resolve()
  window.setOwner(owner, ['b'])
  advance(10)
  window.setDetail('a', a)
  await Promise.resolve()
  expect(window.getDetailsSnapshot()).toEqual([b])
  window.setDetail('b', undefined)
  await Promise.resolve()
  expect(window.getDetailsSnapshot()).toEqual([])
})

test('publishHotActivity=false delivers initial detail and schema changes while skipping activity/action churn', async () => {
  const { window } = windowWithClock()
  const mobileWindow = new SessionDetailWindow(10, {
    now: () => 0,
    schedule: () => 1 as unknown as ReturnType<typeof setTimeout>,
    cancel: () => {},
  }, false)
  const owner = Symbol()
  mobileWindow.setOwner(owner, ['a'])
  let changes = 0
  mobileWindow.subscribeDetails(() => changes++)
  const initial = fakeSession('a', { activity_status: 'reading', last_action: 'open' })
  mobileWindow.setDetail('a', initial)
  await Promise.resolve()
  expect(changes).toBe(1)
  // hot activity/action-only update must not trigger a board rebuild
  mobileWindow.setDetail('a', { ...initial, activity_status: 'coding', last_action: 'edit file.ts' })
  await Promise.resolve()
  expect(changes).toBe(1)
  // runner_schema change still publishes
  const withSchema = { ...initial, runner_schema: { presentation: { label: 'Codex' } } as never }
  mobileWindow.setDetail('a', withSchema)
  await Promise.resolve()
  expect(changes).toBe(2)
  expect(mobileWindow.getDetailsSnapshot()[0]).toBe(withSchema)
  mobileWindow.setDetail('a', {
    ...withSchema,
    runner_schema: structuredClone(withSchema.runner_schema),
    last_action: 'edit another-file.ts',
  })
  await Promise.resolve()
  expect(changes).toBe(2)
  // silence unused variable
  expect(window.getSnapshot()).toEqual([])
})
