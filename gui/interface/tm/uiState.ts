import { useSyncExternalStore } from 'react'
import type { ReadonlyJSONValue } from 'limesync/zero'
import {
  localQuery,
  openTeamMachineLocalStore,
  runLocalTransaction,
  teamMachineLocalStore,
} from '~/features/tm/localData'
import {
  deleteNativeUiStateRowsSync,
  readNativeUiStateSnapshotSync,
} from '~/features/tm/localPersistence'
import { flushOnExit } from './persistLifecycle'

// one piece of UI state: read it anywhere, set it from anywhere, and `use` it in
// a component, which re-renders only when this value changes. backed by the
// shared `ui_state` local table in Team Machine's LocalDataStore (one shared
// SQLite database on native with synchronous pre-paint boot read; isolated
// IndexedDB on web so reloads also keep shell state).
export type UiState<Value> = {
  get: () => Value
  set: (next: Value) => void
  use: () => Value
}

const WRITE_DEBOUNCE_MS = 250

// on native, read saved `ui_state` rows synchronously at module load so the
// very first render already shows the persisted tab, chat, and PiP deck.
// on web, this starts empty and hydrates asynchronously from IndexedDB.
const values = new Map<string, unknown>(Object.entries(readNativeUiStateSnapshotSync()))
const validators = new Map<string, (stored: unknown) => boolean>()
const keyListenersMap = new Map<string, Set<() => void>>()
const touchedKeys = new Set<string>()
const dirtyKeys = new Set<string>()

let writing: Promise<void> | null = null
let writeTimer: ReturnType<typeof setTimeout> | undefined
let hydrated = false
let hydrating = false

function notifyKey(key: string) {
  keyListenersMap.get(key)?.forEach((listener) => listener())
}

function queueWrite(key: string) {
  dirtyKeys.add(key)
  if (writing || writeTimer !== undefined) return
  writeTimer = setTimeout(() => {
    writeTimer = undefined
    if (writing || dirtyKeys.size === 0) return
    void flushUiState().catch(() => {})
  }, WRITE_DEBOUNCE_MS)
}

async function runFlush() {
  // yield one microtask so `writing` is assigned before cleanup even on a sync throw.
  await Promise.resolve()
  try {
    while (dirtyKeys.size > 0) {
      const batchKeys = [...dirtyKeys]
      dirtyKeys.clear()
      const entries = batchKeys.map((key) => ({
        key,
        value: (values.get(key) ?? null) as ReadonlyJSONValue | null,
      }))
      try {
        const now = Date.now()
        await runLocalTransaction(async (tx) => {
          for (const entry of entries) {
            await tx.mutate.ui_state.upsert({
              key: entry.key,
              value: entry.value,
              updated_at: now,
            })
          }
        })
      } catch (error) {
        for (const key of batchKeys) dirtyKeys.add(key)
        throw error
      }
    }
  } finally {
    writing = null
  }
}

export function flushUiState(): Promise<void> {
  if (writeTimer !== undefined) {
    clearTimeout(writeTimer)
    writeTimer = undefined
  }
  if (writing) return writing
  if (dirtyKeys.size === 0) return Promise.resolve()
  writing = runFlush()
  return writing
}

export async function deleteUiStateFile(): Promise<void> {
  if (writeTimer !== undefined) {
    clearTimeout(writeTimer)
    writeTimer = undefined
  }
  dirtyKeys.clear()
  if (writing) {
    await writing.catch(() => {})
    dirtyKeys.clear()
  }
  try {
    await runLocalTransaction(async (tx) => {
      const rows = await tx.run(localQuery.ui_state)
      for (const row of rows) {
        await tx.mutate.ui_state.delete({ key: row.key })
      }
    })
  } catch {
    deleteNativeUiStateRowsSync()
    // reopen immediately so the live LocalDataStore adopts the cleared ui_state
    // rows and bumped SQLite revision if the app stays running (e.g. reload disabled or failed).
    await teamMachineLocalStore.reopen().catch(() => {})
  }
}

async function hydrateUiState(): Promise<void> {
  if (hydrated || hydrating) return
  hydrating = true
  try {
    await openTeamMachineLocalStore()
    const rows = await teamMachineLocalStore.run(localQuery.ui_state)
    hydrated = true
    for (const row of rows) {
      // live changes made before hydration always win over disk
      if (touchedKeys.has(row.key)) continue
      const validator = validators.get(row.key)
      if (validator && !validator(row.value)) continue
      if (Object.is(values.get(row.key), row.value)) continue
      values.set(row.key, row.value)
      notifyKey(row.key)
    }
  } catch {
    // non-fatal; in-memory defaults continue driving the UI
  } finally {
    hydrating = false
  }
}

void hydrateUiState()

flushOnExit(flushUiState)

export function uiState<Value>(
  key: string,
  initial: Value,
  isValue: (stored: unknown) => stored is Value,
): UiState<Value> {
  validators.set(key, isValue)
  if (!isValue(values.get(key))) values.set(key, initial)
  let listeners = keyListenersMap.get(key)
  if (!listeners) {
    listeners = new Set()
    keyListenersMap.set(key, listeners)
  }
  const get = () => values.get(key) as Value
  const subscribe = (listener: () => void) => {
    void hydrateUiState()
    listeners!.add(listener)
    return () => {
      listeners!.delete(listener)
    }
  }
  return {
    get,
    set(next) {
      // record live intent even when `next` matches the pre-hydration default so
      // recovery clears (e.g. `openChat.set('')`) block hydration from restoring
      // stale persisted state and write the cleared value to disk.
      touchedKeys.add(key)
      const prev = get()
      if (!Object.is(next, prev)) {
        values.set(key, next)
        notifyKey(key)
        queueWrite(key)
      } else if (!hydrated) {
        queueWrite(key)
      }
    },
    // call it from a named `useX` hook: the react compiler treats a bare
    // `state.use()` in a component as a plain value and memoizes it away.
    use: () => useSyncExternalStore(subscribe, get, get),
  }
}

// many values of one kind under a single key, one per id (a scroll offset per
// card, a choice per chat). the newest `limit` ids are kept, so ids that stop
// being used age out instead of growing the row forever.
export type UiStateMap<Value> = {
  get: (id: string) => Value | undefined
  set: (id: string, next: Value | undefined) => void
}

const isRecord = (stored: unknown): stored is Record<string, unknown> =>
  !!stored && typeof stored === 'object' && !Array.isArray(stored)

export function uiStateMap<Value>(
  key: string,
  isValue: (stored: unknown) => stored is Value,
  limit: number,
): UiStateMap<Value> {
  const state = uiState<Record<string, unknown>>(key, {}, isRecord)
  return {
    get(id) {
      const stored = state.get()[id]
      return isValue(stored) ? stored : undefined
    },
    set(id, next) {
      const current = state.get()
      if (Object.is(current[id], next)) return
      // re-inserting moves the id to the newest end, which is what the limit trims from the front of.
      const { [id]: _previous, ...rest } = current
      if (next === undefined) {
        state.set(rest)
        return
      }
      const ids = Object.keys(rest)
      const kept = ids.length >= limit ? ids.slice(ids.length - limit + 1) : ids
      const out: Record<string, unknown> = {}
      for (const keep of kept) out[keep] = rest[keep]
      out[id] = next
      state.set(out)
    },
  }
}
