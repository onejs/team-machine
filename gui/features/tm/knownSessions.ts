// Synchronous mirror of the active TeamMachineProvider's known session rows.
// Lets imperative navigation callers (such as iOS phone push) verify whether a
// target session is already resolved locally without creating a cycle back into
// store.tsx.
let activeOwner: symbol | undefined
const emptySessions: ReadonlyMap<string, unknown> = new Map()
let readKnownSessions = () => emptySessions

export function setKnownSessions(owner: symbol, read: () => ReadonlyMap<string, unknown>) {
  activeOwner = owner
  readKnownSessions = read
}

export function clearKnownSessions(owner: symbol) {
  if (activeOwner !== owner) return
  activeOwner = undefined
  readKnownSessions = () => emptySessions
}

export function hasKnownSession(sessionId: string): boolean {
  return readKnownSessions().has(sessionId)
}

export function getKnownSessionRows<T = unknown>(): T[] {
  return Array.from(readKnownSessions().values()) as T[]
}
