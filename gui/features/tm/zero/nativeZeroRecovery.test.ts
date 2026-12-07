import { expect, jest, mock, test } from 'bun:test'
import { manageNativeZeroConnection } from './nativeZeroConnection'

type Client = Parameters<typeof manageNativeZeroConnection>[0]
type ConnectionState = Client['connection']['state']['current']

test('foreground Zero keeps retrying after a transient auth rejection and reopens its wake channel', async () => {
  jest.useFakeTimers()
  const rejected = { name: 'needs-auth', reason: { type: 'query', status: 401 } } as const
  let current: ConnectionState = rejected
  const listeners = new Set<(state: ConnectionState) => void>()
  const publish = (state: ConnectionState) => {
    current = state
    for (const listener of listeners) listener(state)
  }
  let daemonReady = false
  const connect = mock(async () => {
    publish({ name: 'connecting' })
    publish(daemonReady ? { name: 'connected' } : rejected)
  })
  const setActive = mock((_active: boolean) => {})
  const recovery = manageNativeZeroConnection({
    closed: false,
    connection: {
      state: {
        get current() { return current },
        subscribe(listener) {
          listeners.add(listener)
          return () => { listeners.delete(listener) }
        },
      },
      connect,
    },
    setActive,
  })
  try {
    recovery.setForeground(true)
    jest.advanceTimersByTime(240_000)
    expect(connect.mock.calls.length).toBeGreaterThan(8)

    recovery.setForeground(false)
    connect.mockClear()
    jest.advanceTimersByTime(60_000)
    expect(connect).not.toHaveBeenCalled()

    daemonReady = true
    recovery.setForeground(true)
    expect(connect).toHaveBeenCalledTimes(1)
    expect<ConnectionState>(current).toEqual({ name: 'connected' })

    setActive.mockClear()
    await recovery.reconnect()
    expect(setActive.mock.calls).toEqual([[false], [true]])
  } finally {
    recovery.stop()
    jest.useRealTimers()
  }
})

type OpenOptions = Parameters<
  typeof import('./createNativeTeamMachineZero.native').createNativeTeamMachineZero
>[0]

test('a daemon replica rejection replaces the client and preserves the old journal', async () => {
  const storage = new Map<string, string>()
  const opens: OpenOptions[] = []
  const close = mock(async () => {})
  const remove = mock(async () => {})
  const setOnline = mock((_online: boolean) => {})
  mock.module('one', () => ({
    One: {
      Storage: {
        getItem: (key: string) => storage.get(key),
        setItem: (key: string, value: string) => storage.set(key, value),
      },
    },
  }))
  mock.module('./createNativeTeamMachineZero.native', () => ({
    createNativeTeamMachineZero: async (options: OpenOptions) => {
      opens.push(options)
      return { closed: false, close, delete: remove, setOnline }
    },
  }))
  const { acquireNativeZero } = await import('./useNativeZero.ios')
  const target = { server: 'http://127.0.0.1:12345/zero', storageKey: 'daemon-restart', generation: 0 }
  const initial = acquireNativeZero(target)
  await initial.entry.promise

  opens[0]!.onError(new Error('Orez pull failed: 503'))
  const same = acquireNativeZero(target)
  expect(same.entry).toBe(initial.entry)
  same.release()

  const error = new Error('CLIENT_STATE_NOT_FOUND: server acknowledgement exceeds local journal (op=beginPull)')
  opens[0]!.onError(error)
  expect([...storage.values()]).toEqual(['1'])
  opens[0]!.onReplicaReset()
  const replacement = acquireNativeZero(target)
  initial.release()
  try {
    await replacement.entry.promise
    expect(opens.map(({ storeEpoch }) => storeEpoch)).toEqual([0, 1])
    expect([...storage.values()]).toEqual(['1'])
    expect(setOnline.mock.calls).toEqual([[false]])
    expect(close).toHaveBeenCalledTimes(1)
    expect(remove).not.toHaveBeenCalled()
  } finally {
    replacement.release()
  }
})
