import { flushStableCloudTransport } from './writer-core'

type ResultType = 'unknown' | 'complete' | 'error'

export type HeldView = {
  addListener(listener: (data: never, resultType: ResultType) => void): () => void
  destroy(): void
}

export type FleetView<Data> = HeldView & { readonly data: Data }

export type FleetViewHold<Views extends Record<string, HeldView>> = {
  /** the open views, or undefined while released. */
  current(): Views | undefined
  /** open the views if released and resolve once each reports complete, or at the deadline. */
  demand(deadlineMs: number): Promise<Views>
  /** release views no request has demanded for the idle window. */
  tick(): void
  destroy(): void
}

// every view a participant holds is maintained for it on every push anywhere
// in the network: the edge wakes it, it pulls, and each session that starts or
// exits writes membership rows for it. a participant that only answers its
// own local requests holds the views while those requests arrive and releases
// them after `idleMs`; without `idleMs` the views open now and stay open.
// initial hydration is awaited once; hydrated views answer at once, even while
// they are reconnecting.
export function createFleetViewHold<Views extends Record<string, HeldView>>(options: {
  open: () => Views
  transport: { flush(): Promise<void> }
  idleMs?: number
  now?: () => number
}): FleetViewHold<Views> {
  const now = options.now ?? Date.now
  let held: { views: Views; hydrated?: Promise<void>; stop: () => void } | undefined
  let demandedAtMs = now()

  const open = (hydrate: boolean) => {
    const views = options.open()
    const unsubscribes: (() => void)[] = []
    const entry: NonNullable<typeof held> = {
      views,
      stop() {
        for (const unsubscribe of unsubscribes) unsubscribe()
        for (const view of Object.values(views)) view.destroy()
      },
    }
    if (hydrate) {
      entry.hydrated = Promise.all(
        Object.values(views).map((view) => new Promise<void>((resolve) => {
          unsubscribes.push(view.addListener((_data, resultType) => {
            // an errored view never completes; the request answers from what
            // arrived and projection completeness reports the rest.
            if (resultType !== 'unknown') resolve()
          }))
        })),
      ).then(() => {
        // hydration is the listeners' only job; held views keep receiving
        // every push until release, so they detach once it is done.
        for (const unsubscribe of unsubscribes.splice(0)) unsubscribe()
        entry.hydrated = undefined
      })
    }
    held = entry
    return entry
  }
  if (options.idleMs === undefined) open(true)

  return {
    current: () => held?.views,
    async demand(deadlineMs) {
      demandedAtMs = now()
      const entry = held ?? open(true)
      if (!entry.hydrated) return entry.views
      let timer: ReturnType<typeof setTimeout> | undefined
      // flush ships the new desired queries now instead of at the safety poll.
      // a failed flush leaves zero retrying; the request still answers from
      // whatever arrived by its deadline, and completeness reports the rest.
      void flushStableCloudTransport(options.transport, deadlineMs).catch(() => {})
      await Promise.race([
        entry.hydrated,
        new Promise<void>((resolve) => { timer = setTimeout(resolve, Math.max(0, deadlineMs - now())) }),
      ])
      clearTimeout(timer)
      return entry.views
    },
    tick() {
      if (held && options.idleMs !== undefined && now() - demandedAtMs >= options.idleMs) {
        held.stop()
        held = undefined
      }
    },
    destroy() {
      held?.stop()
      held = undefined
    },
  }
}
