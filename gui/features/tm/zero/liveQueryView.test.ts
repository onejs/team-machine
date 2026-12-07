import { expect, jest, mock, test } from 'bun:test'
import { SubscriptionGate } from '../liveSubscriptionGate'
import { liveQueryView, type ZeroMaterializer } from './liveQueryView'
import {
  _setScrollStateForTest,
  cancelScrollUpdate,
  coalesceBackgroundRosterWakes,
  deferWhileScrolling,
  forgetLiveWake,
  gateLiveWake,
} from './scrollUpdates'

type ViewListener = Parameters<ReturnType<ZeroMaterializer['materialize']>['addListener']>[0]

function client() {
  const views: {
    notify: ViewListener
    updates: unknown[]
    unsubscribed: boolean
    destroyed: boolean
  }[] = []
  return {
    views,
    closed: false,
    materialize(_query: unknown, options?: { ttl?: unknown }) {
      if (this.closed) throw new Error('client closed')
      const state = {
        notify: (() => {}) as ViewListener,
        updates: [options?.ttl],
        unsubscribed: false,
        destroyed: false,
      }
      views.push(state)
      return {
        addListener(listener: ViewListener) {
          state.notify = listener
          listener([], 'unknown')
          return () => { state.unsubscribed = true }
        },
        updateTTL(ttl: unknown) {
          if (state.destroyed) throw new Error('view destroyed')
          state.updates.push(ttl)
        },
        destroy() {
          state.destroyed = true
        },
      }
    },
  }
}

test('committed views share one subscription and retire independently on client rotation', () => {
  jest.useFakeTimers()
  try {
    const first = client()
    const render = (zero: ZeroMaterializer) => liveQueryView(zero, 'sessions', {}, false)
    render(first)
    const a = render(first)
    const b = render(first)
    expect(first.views).toHaveLength(0)

    const onFirst = mock(() => {})
    const onSecond = mock(() => {})
    const unmountA = a.subscribe(onFirst, '5m')
    const unmountB = b.subscribe(onSecond, '5m')
    expect(first.views).toHaveLength(1)
    const old = first.views[0]!
    expect(old.updates).toEqual(['5m'])
    const rows = ['local']
    old.notify(rows, 'unknown')
    old.notify(rows, 'complete')
    const complete = b.getSnapshot()
    expect(complete[0]).toBe(rows)
    expect(complete[1].type).toBe('complete')
    const completeCalls = onSecond.mock.calls.length
    old.notify(rows, 'complete')
    expect(onSecond).toHaveBeenCalledTimes(completeCalls)
    old.notify([], 'unknown')
    expect(b.getSnapshot()).toBe(complete)
    old.notify([], 'complete')
    expect(b.getSnapshot()[0]).toEqual([])

    unmountA()
    jest.advanceTimersByTime(10)
    expect(old.destroyed).toBe(false)
    first.closed = true
    old.destroyed = true
    const calls = onSecond.mock.calls.length
    old.notify(['retired'], 'complete')
    expect(onSecond).toHaveBeenCalledTimes(calls)
    const unmountClosed = render(first).subscribe(mock(() => {}), 'none')
    expect(first.views).toHaveLength(1)
    expect(old.updates).toEqual(['5m'])

    const next = client()
    const replacement = render(next)
    expect(replacement.getSnapshot()[1].type).toBe('unknown')
    const unmountNext = replacement.subscribe(mock(() => {}), 'none')
    next.views[0]!.notify(['replacement'], 'complete')
    unmountB()
    unmountClosed()
    jest.advanceTimersByTime(10)
    expect(old.unsubscribed).toBe(true)
    expect(replacement.getSnapshot()[0]).toEqual(['replacement'])
    expect(next.views[0]!.destroyed).toBe(false)
    unmountNext()
    jest.advanceTimersByTime(10)
    expect(next.views[0]!.destroyed).toBe(true)
  } finally {
    jest.useRealTimers()
  }
})

test('live query views defer changed results during a scroll and publish the latest result on settle', () => {
  jest.useFakeTimers()
  const scroll = {}
  try {
    const zero = client()
    const roster = liveQueryView(zero, 'roster', {}, false, true)
    const onRoster = mock(() => {})
    const stopRoster = roster.subscribe(onRoster, 'none')

    _setScrollStateForTest(scroll, true)
    zero.views[0]!.notify(['s1'], 'complete')
    zero.views[0]!.notify(['s1', 's2'], 'complete')
    zero.views[0]!.notify(['s1', 's2', 's3'], 'complete')
    expect(onRoster).toHaveBeenCalledTimes(1)
    expect(roster.getSnapshot()[0]).toEqual(['s1'])

    _setScrollStateForTest(scroll, false)
    jest.advanceTimersByTime(16)
    expect(onRoster).toHaveBeenCalledTimes(2)
    expect(roster.getSnapshot()[0]).toEqual(['s1', 's2', 's3'])
    stopRoster()
    jest.advanceTimersByTime(10)
  } finally {
    _setScrollStateForTest(scroll, false)
    jest.useRealTimers()
  }
})

test('background roster wakes and row subscriptions resume in separate frames after scrolling', () => {
  jest.useFakeTimers()
  const release = coalesceBackgroundRosterWakes()
  const pull = mock(() => {})
  const wake = gateLiveWake(pull)
  const scroll = {}
  const gate = new SubscriptionGate(false)
  const rowsResumed = mock(() => {})
  const stop = gate.subscribe(rowsResumed)
  const resumeRows = () => gate.setActive(true)
  try {
    wake()
    wake()
    expect(pull).toHaveBeenCalledTimes(1)
    _setScrollStateForTest(scroll, true)
    jest.advanceTimersByTime(500)
    wake()
    wake()
    expect(pull).toHaveBeenCalledTimes(1)
    expect(deferWhileScrolling(resumeRows)).toBe(true)
    expect(rowsResumed).not.toHaveBeenCalled()
    _setScrollStateForTest(scroll, false)
    jest.advanceTimersByTime(16)
    expect(pull).toHaveBeenCalledTimes(2)
    expect(rowsResumed).not.toHaveBeenCalled()
    jest.advanceTimersByTime(16)
    expect(rowsResumed).toHaveBeenCalledTimes(1)
    wake()
    expect(pull).toHaveBeenCalledTimes(2)
  } finally {
    cancelScrollUpdate(resumeRows)
    stop()
    release()
    _setScrollStateForTest(scroll, false)
    forgetLiveWake(pull)
    jest.useRealTimers()
  }
  expect(pull).toHaveBeenCalledTimes(3)
  wake()
  expect(pull).toHaveBeenCalledTimes(4)
})
