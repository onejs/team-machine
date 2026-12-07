import { describe, expect, test } from 'bun:test'

import { createFleetViewHold, type FleetView } from './fleet-view-hold'

function createFakeRouteView(): {
  view: FleetView<readonly { machine_id: string; daemon_state?: string }[]>
  complete(rows: readonly { machine_id: string; daemon_state?: string }[]): void
} {
  let rows: readonly { machine_id: string; daemon_state?: string }[] = []
  const listeners = new Set<(data: never, resultType: 'unknown' | 'complete' | 'error') => void>()
  return {
    view: {
      get data() {
        return rows
      },
      addListener(listener) {
        listeners.add(listener)
        return () => {
          listeners.delete(listener)
        }
      },
      destroy() {
        listeners.clear()
      },
    },
    complete(next) {
      rows = next
      for (const listener of [...listeners]) {
        listener(rows as never, 'complete')
      }
    },
  }
}

describe('createFleetViewHold', () => {
  test('standing views flush and await initial hydration on first demand', async () => {
    const fake = createFakeRouteView()
    let flushes = 0
    const hold = createFleetViewHold({
      open: () => ({ routes: fake.view }),
      transport: {
        async flush() {
          flushes += 1
          fake.complete([{ machine_id: 'mc-studio', daemon_state: 'restarting' }])
        },
      },
    })

    const demanded = await hold.demand(Date.now() + 5_000)
    expect(flushes).toBe(1)
    expect(demanded.routes.data).toEqual([{ machine_id: 'mc-studio', daemon_state: 'restarting' }])

    const again = await hold.demand(Date.now() + 5_000)
    expect(flushes).toBe(1)
    expect(again.routes.data).toEqual([{ machine_id: 'mc-studio', daemon_state: 'restarting' }])
    hold.destroy()
  })

  test('reuses live rows until idle and rehydrates after release', async () => {
    let now = 0
    let opened = 0
    let fake = createFakeRouteView()
    const hold = createFleetViewHold({
      now: () => now,
      idleMs: 120_000,
      open: () => {
        opened += 1
        fake = createFakeRouteView()
        return { routes: fake.view }
      },
      transport: { async flush() { fake.complete([{ machine_id: 'first' }]) } },
    })

    expect((await hold.demand(5_000)).routes.data[0]?.machine_id).toBe('first')
    now = 60_000
    fake.complete([{ machine_id: 'updated' }])
    expect((await hold.demand(now + 5_000)).routes.data[0]?.machine_id).toBe('updated')
    expect(opened).toBe(1)
    now += 120_000
    hold.tick()
    expect(hold.current()).toBeUndefined()
    expect((await hold.demand(now + 5_000)).routes.data[0]?.machine_id).toBe('first')
    expect(opened).toBe(2)
    hold.destroy()
  })
})
