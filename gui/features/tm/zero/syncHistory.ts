import type { HttpPullTransport } from 'limesync/client'

const lastPull = new Map<string, number>()
const observed = new WeakSet<HttpPullTransport>()

export function observeSyncPulls(origin: string, transport: HttpPullTransport) {
  if (observed.has(transport)) return
  observed.add(transport)
  transport.subscribeLifecycle((event) => {
    if (event.type === 'pull' && event.generation === event.activeGeneration && !event.queryErrors?.length) {
      lastPull.set(origin, event.timestamp)
    }
  })
}

export function lastSyncAt(origin: string) {
  return lastPull.get(origin)
}
