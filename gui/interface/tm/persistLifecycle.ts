// every store that debounces writes to disk (ui state, composer drafts, the
// draft library) registers its flush here once. leaving the app runs them all:
// backgrounding, a page hide, or an in-place reload, which ends the js context
// without waiting for a debounced write to fire.
type Flush = () => void | Promise<unknown>

const flushes: Flush[] = []
let subscribed = false

export function flushOnExit(flush: Flush) {
  flushes.push(flush)
  if (subscribed) return
  subscribed = true
  const onePlatform = typeof process !== 'undefined' ? process.env.ONE_PLATFORM : undefined
  if (onePlatform && onePlatform !== 'web') {
    void subscribeToNativeBackground()
    return
  }
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'hidden') void flushPersistedState()
    })
  }
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.addEventListener('pagehide', () => void flushPersistedState())
  }
}

// resolves once every registered store has written what it holds.
export async function flushPersistedState(): Promise<void> {
  await Promise.allSettled(flushes.map(async (flush) => flush()))
}

async function subscribeToNativeBackground() {
  const { One } = await import('one')
  One.AppState.subscribe((state) => {
    if (state !== 'active') void flushPersistedState()
  })
}
