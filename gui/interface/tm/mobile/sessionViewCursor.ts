import { useMemo, useSyncExternalStore } from 'react'
import type { LiveSubscriptionGate } from '~/features/tm/liveSubscriptionGate'
import {
  localQuery,
  openTeamMachineLocalStore,
  runLocalTransaction,
  teamMachineLocalStore,
} from '~/features/tm/localData'
import {
  advanceSessionViewCursor,
  pruneSessionViewCursors,
  seedMissingSessionViewCursors,
  sameSessionViewCursors,
  type SessionViewCursorSeed,
} from './sessionViewCursorModel'

// per-session overview view cursors backed by the shared `session_view_cursor`
// local table in Team Machine's LocalDataStore (one shared SQLite database on
// native, isolated IndexedDB on web). reads are sync off the in-memory record;
// writes commit only dirty changed/pruned rows atomically in a single
// cross-tab-safe transaction and re-queue deltas on transient failure.

// Sessions are ephemeral and the fleet creates them constantly, so an unpruned
// record grows forever. The overview query is capped at 300 rows, leaving room
// to preserve every currently visible session while retaining another 300 recent
// cursors.
const MAX_CURSORS = 600
const MAX_HYDRATE_ATTEMPTS = 5

export type SessionViewCursors = Readonly<Record<string, number>>

let cursors: Record<string, number> = {}
let hydrated = false
let hydrating = false
let hydrateAttempts = 0
let flushing: Promise<void> | null = null
const dirtyUpserts = new Set<string>()
const dirtyDeletes = new Set<string>()
let snapshot = { cursors: cursors as SessionViewCursors, hydrated }
const listeners = new Set<() => void>()

function notify() {
  snapshot = { cursors, hydrated }
  listeners.forEach((listener) => listener())
}

async function runCursorFlush() {
  // yield one microtask so `flushing` is assigned before cleanup even on a sync throw.
  await Promise.resolve()
  try {
    while (dirtyUpserts.size > 0 || dirtyDeletes.size > 0) {
      const batchUpsertKeys = [...dirtyUpserts]
      const batchDeleteKeys = hydrated ? [...dirtyDeletes] : []
      dirtyUpserts.clear()
      if (hydrated) dirtyDeletes.clear()
      if (batchUpsertKeys.length === 0 && batchDeleteKeys.length === 0) break

      const upsertPayload = new Map<string, number>()
      for (const sessionId of batchUpsertKeys) {
        const ts = cursors[sessionId]
        if (typeof ts === 'number' && Number.isFinite(ts)) {
          upsertPayload.set(sessionId, ts)
        }
      }
      const deletePayload = batchDeleteKeys.filter((sessionId) => !Object.hasOwn(cursors, sessionId))
      if (upsertPayload.size === 0 && deletePayload.length === 0) continue

      try {
        await runLocalTransaction(async (tx) => {
          const existingRows = await tx.run(localQuery.session_view_cursor)
          const existingById = new Map(existingRows.map((row) => [row.session_id, row.viewed_ts_ms]))
          for (const sessionId of deletePayload) {
            if (existingById.has(sessionId)) {
              await tx.mutate.session_view_cursor.delete({ session_id: sessionId })
            }
          }
          for (const [sessionId, ts] of upsertPayload) {
            const diskTs = existingById.get(sessionId)
            const nextTs = diskTs !== undefined && diskTs > ts ? diskTs : ts
            if (diskTs !== nextTs) {
              await tx.mutate.session_view_cursor.upsert({
                session_id: sessionId,
                viewed_ts_ms: nextTs,
              })
            }
          }
        })
      } catch {
        // re-queue failed delta so a transient error never permanently drops a cursor update.
        for (const sessionId of batchUpsertKeys) dirtyUpserts.add(sessionId)
        for (const sessionId of batchDeleteKeys) dirtyDeletes.add(sessionId)
        break
      }
    }
  } finally {
    flushing = null
  }
}

function flushCursors() {
  if (flushing) return
  if (dirtyUpserts.size === 0 && (!hydrated || dirtyDeletes.size === 0)) return
  flushing = runCursorFlush()
}

function hydrate() {
  if (hydrated || hydrating || hydrateAttempts >= MAX_HYDRATE_ATTEMPTS) return
  hydrating = true
  hydrateAttempts += 1
  void (async () => {
    try {
      await openTeamMachineLocalStore()
      const rows = await teamMachineLocalStore.run(localQuery.session_view_cursor)
      const diskMap = new Map<string, number>()
      let merged = cursors
      for (const row of rows) {
        diskMap.set(row.session_id, row.viewed_ts_ms)
        merged = advanceSessionViewCursor(merged, row.session_id, row.viewed_ts_ms)
      }
      const pruned = pruneSessionViewCursors(merged, MAX_CURSORS)
      cursors = pruned
      hydrated = true
      for (const [sessionId, ts] of Object.entries(pruned)) {
        const diskTs = diskMap.get(sessionId)
        if (diskTs === undefined || ts > diskTs) {
          dirtyUpserts.add(sessionId)
          dirtyDeletes.delete(sessionId)
        }
      }
      for (const sessionId of diskMap.keys()) {
        if (!Object.hasOwn(pruned, sessionId)) {
          dirtyDeletes.add(sessionId)
          dirtyUpserts.delete(sessionId)
        }
      }
      notify()
      flushCursors()
    } catch {
      // leave `hydrated = false` so a failed read retries later and never triggers
      // full-table deletion of previously persisted cursors.
    } finally {
      hydrating = false
    }
  })()
}

function write(
  unpruned: Record<string, number>,
  preserveSessionIds: readonly string[] = [],
) {
  const next = pruneSessionViewCursors(unpruned, MAX_CURSORS, preserveSessionIds)
  // A capped store can legitimately reject a cursor outside the preserved
  // overview window. Never publish an identity-only rewrite: the seeding effect
  // would observe the same missing cursor and schedule this write forever.
  if (sameSessionViewCursors(cursors, next)) return
  const prev = cursors
  cursors = next
  for (const [sessionId, ts] of Object.entries(next)) {
    if (prev[sessionId] !== ts) {
      dirtyUpserts.add(sessionId)
      dirtyDeletes.delete(sessionId)
    }
  }
  if (hydrated) {
    for (const sessionId of Object.keys(prev)) {
      if (!Object.hasOwn(next, sessionId)) {
        dirtyDeletes.add(sessionId)
        dirtyUpserts.delete(sessionId)
      }
    }
  }
  notify()
  if (!hydrated && !hydrating) {
    hydrate()
  }
  flushCursors()
}

export function seedSessionViewCursors(
  sessions: readonly SessionViewCursorSeed[],
) {
  if (!hydrated) return
  const next = seedMissingSessionViewCursors(cursors, sessions)
  if (next !== cursors) write(next, sessions.map((session) => session.sessionId))
}

export function markSessionViewed(sessionId: string, viewedTsMs: number) {
  const next = advanceSessionViewCursor(cursors, sessionId, viewedTsMs)
  if (next === cursors) return
  write(next, [sessionId])
}

function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}

const readUndefinedCursor = (): number | undefined => undefined

export function useSessionViewCursor(
  id: string | undefined,
  gate?: LiveSubscriptionGate,
) {
  const [subscribeCursor, read] = useMemo(() => {
    if (!id) return [unsubscribeNothing, readUndefinedCursor] as const
    if (!gate) {
      return [subscribe, () => cursors[id]] as const
    }
    let initialized = false
    let cached: number | undefined
    const readCursor = () => {
      if (gate.active) {
        initialized = true
        cached = cursors[id]
        return cached
      }
      return initialized ? cached : undefined
    }
    const subscribeGated = (listener: () => void) => {
      const onSource = () => {
        if (gate.active) listener()
      }
      const unsubStore = subscribe(onSource)
      const unsubGate = gate.subscribe(listener)
      return () => {
        unsubStore()
        unsubGate()
      }
    }
    return [subscribeGated, readCursor] as const
  }, [gate, id])
  return useSyncExternalStore(subscribeCursor, read, read)
}

const unsubscribeNothing = () => () => {}

const readHydrated = (): boolean => hydrated

export function readSessionViewCursors(): SessionViewCursors {
  hydrate()
  return cursors
}

export function useSessionViewCursorsHydrated(): boolean {
  hydrate()
  return useSyncExternalStore(subscribe, readHydrated, readHydrated)
}

export function useSessionHasUnseen(
  id: string | undefined,
  lastAgentMessageTsMs: number | undefined,
  gate?: LiveSubscriptionGate,
  initialUnseen = false,
): boolean {
  const [subscribeUnseen, read] = useMemo(() => {
    if (!id || !lastAgentMessageTsMs) return [unsubscribeNothing, () => initialUnseen] as const
    const readNow = () => {
      const viewedAt = cursors[id]
      return viewedAt !== undefined && lastAgentMessageTsMs > viewedAt
    }
    if (!gate) return [subscribe, readNow] as const
    let initialized = false
    let cached = initialUnseen
    const readGated = () => {
      if (gate.active) {
        initialized = true
        cached = readNow()
        return cached
      }
      return initialized ? cached : initialUnseen
    }
    const subscribeGated = (listener: () => void) => {
      const onSource = () => {
        if (gate.active) listener()
      }
      const unsubStore = subscribe(onSource)
      const unsubGate = gate.subscribe(listener)
      return () => {
        unsubStore()
        unsubGate()
      }
    }
    return [subscribeGated, readGated] as const
  }, [gate, id, initialUnseen, lastAgentMessageTsMs])
  return useSyncExternalStore(subscribeUnseen, read, read)
}

export function useSessionViewCursors(enabled = true) {
  hydrate()
  const [subscribeSnapshot, readSnapshot] = useMemo(() => {
    let cached = snapshot
    return [
      enabled ? subscribe : unsubscribeNothing,
      () => {
        if (enabled) cached = snapshot
        return cached
      },
    ] as const
  }, [enabled])
  return useSyncExternalStore(subscribeSnapshot, readSnapshot, readSnapshot)
}
