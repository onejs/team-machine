import { isSessionCacheSnapshot, type SessionCacheSnapshot } from './sessionCacheModel'
import { sessionCacheStorage } from '~/features/tm/sessionCacheStorage'

export type { SessionCacheSnapshot }

let activeScope: string | undefined
let cache: SessionCacheSnapshot | null = null
let hydration: Promise<SessionCacheSnapshot | null> | undefined
let generation = 0
let pendingIO = Promise.resolve()

// native writes and deletion share one file. a completed logout must follow any write already in progress.
function persist(snapshot: SessionCacheSnapshot | null, scope = activeScope) {
  const revision = ++generation
  pendingIO = pendingIO.then(async () => {
    if (snapshot && revision !== generation) return
    if (snapshot) await sessionCacheStorage.write(JSON.stringify({ scope, snapshot }))
    else await sessionCacheStorage.remove()
  }).catch(() => {})
  return pendingIO
}

export function readSessionCache(scope: string): SessionCacheSnapshot | null {
  return scope === activeScope ? cache : null
}

export function writeSessionCache(scope: string, snapshot: SessionCacheSnapshot): void {
  if (scope !== activeScope) return
  cache = snapshot
  void persist(snapshot)
}

export function clearSessionCache(): Promise<void> {
  activeScope = undefined
  cache = null
  hydration = undefined
  return persist(null)
}

export function hydrateSessionCache(scope: string): Promise<SessionCacheSnapshot | null> {
  if (scope === activeScope && hydration) return hydration.then(() => readSessionCache(scope))
  activeScope = scope
  cache = null
  const revision = ++generation
  hydration = pendingIO.then(async () => {
    if (revision !== generation) return null
    const raw = sessionCacheStorage.readSync?.() ?? await sessionCacheStorage.readAsync?.()
    if (revision !== generation || !raw) return null
    let stored
    try { stored = JSON.parse(raw) } catch {}
    if (stored?.scope === scope && isSessionCacheSnapshot(stored.snapshot)) cache = stored.snapshot
    else void persist(null)
    return cache
  }).catch(() => null)
  return hydration
}
