import { useSyncExternalStore } from 'react'
import type { ChatControls, SessionRow } from './zeroSchema'

// a settings change this device asked of a session: pause, chat controls, or
// the runner and its options. every session row reader sees it at once.
export type SessionChange = {
  paused?: boolean
  chat_controls?: Partial<ChatControls>
  runner?: string
  runner_options?: Record<string, string | boolean>
}

type Entry = {
  seq: number
  change: SessionChange
  // the row's values for the changed fields when the change was asked, so an
  // acknowledged change ends once the owner projects anything new for them.
  before?: string
  acknowledged: boolean
}

let entries: ReadonlyMap<string, Entry> = new Map()
let nextSeq = 0
const listeners = new Set<() => void>()

function write(next: ReadonlyMap<string, Entry>) {
  entries = next
  for (const listener of listeners) listener()
}

// replaces the entry only while it is still request `seq`'s.
function update(sessionId: string, seq: number, entry: Entry | undefined) {
  if (entries.get(sessionId)?.seq !== seq) return
  const next = new Map(entries)
  if (entry) next.set(sessionId, entry)
  else next.delete(sessionId)
  write(next)
}

export function subscribePendingSessionChanges(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function readPendingSessionChanges() {
  return entries
}

export function usePendingSessionChanges() {
  return useSyncExternalStore(subscribePendingSessionChanges, readPendingSessionChanges, readPendingSessionChanges)
}

// the owning machine's projection stays the one authority: the change shows on
// every row until the row carries it, the owner projects other values for
// those fields after acknowledging it, or the write fails. `applied` reads
// what the owner actually applied from the write's result.
export async function changeSession<T>(
  sessionId: string,
  change: SessionChange,
  send: () => Promise<T>,
  applied?: (result: T) => SessionChange,
): Promise<T> {
  const seq = ++nextSeq
  const next = new Map(entries)
  next.set(sessionId, { seq, change: mergeChanges(entries.get(sessionId)?.change, change), acknowledged: false })
  write(next)
  try {
    const result = await send()
    const current = entries.get(sessionId)
    if (current) {
      update(sessionId, seq, {
        ...current,
        change: applied ? mergeChanges(current.change, applied(result)) : current.change,
        acknowledged: true,
      })
    }
    return result
  } catch (error) {
    update(sessionId, seq, undefined)
    throw error
  }
}

function mergeChanges(base: SessionChange | undefined, change: SessionChange): SessionChange {
  const merged = { ...base, ...change }
  if (base?.chat_controls && change.chat_controls) merged.chat_controls = { ...base.chat_controls, ...change.chat_controls }
  return merged
}

function fields(row: SessionRow, change: SessionChange) {
  return JSON.stringify([
    change.paused !== undefined ? row.paused ?? false : null,
    change.chat_controls ? row.chat_controls ?? null : null,
    change.runner !== undefined ? row.runner ?? null : null,
    change.runner_options ? row.runner_options ?? null : null,
  ])
}

function carries(row: SessionRow, change: SessionChange) {
  if (change.paused !== undefined && (row.paused ?? false) !== change.paused) return false
  if (change.chat_controls) {
    const controls = row.chat_controls
    if (!controls) return false
    for (const [key, value] of Object.entries(change.chat_controls)) {
      if (controls[key as keyof ChatControls] !== value) return false
    }
  }
  if (change.runner !== undefined && row.runner !== change.runner) return false
  if (change.runner_options) {
    const options = row.runner_options ?? {}
    const keys = new Set([...Object.keys(options), ...Object.keys(change.runner_options)])
    for (const key of keys) if (options[key] !== change.runner_options[key]) return false
  }
  return true
}

// called by each session row source after it reads new rows.
export function reconcilePendingSessionChanges(rows: readonly SessionRow[]) {
  if (!entries.size) return
  let next: Map<string, Entry> | undefined
  for (const row of rows) {
    const entry = entries.get(row.id)
    if (!entry) continue
    const now = fields(row, entry.change)
    const settled = carries(row, entry.change) || (entry.acknowledged && entry.before !== undefined && now !== entry.before)
    if (!settled && entry.before !== undefined) continue
    next ??= new Map(entries)
    if (settled) next.delete(row.id)
    else next.set(row.id, { ...entry, before: now })
  }
  if (next) write(next)
}

function applyChange(row: SessionRow, change: SessionChange): SessionRow {
  return {
    ...row,
    ...(change.paused !== undefined ? { paused: change.paused } : {}),
    ...(change.chat_controls && row.chat_controls ? { chat_controls: { ...row.chat_controls, ...change.chat_controls } } : {}),
    ...(change.runner !== undefined ? { runner: change.runner } : {}),
    ...(change.runner_options ? { runner_options: change.runner_options } : {}),
  }
}

// rows as this device should show them; the same array when nothing is pending.
export function withPendingSessionChanges<T extends readonly SessionRow[]>(
  rows: T,
  pending: ReadonlyMap<string, Entry>,
): T {
  if (!pending.size) return rows
  let changed = false
  const next = rows.map((row) => {
    const entry = pending.get(row.id)
    if (!entry) return row
    changed = true
    return applyChange(row, entry.change)
  })
  return (changed ? next : rows) as T
}
