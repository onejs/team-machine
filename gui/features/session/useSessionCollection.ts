import { createContext, createElement, useContext, useEffect, useMemo, useState, useSyncExternalStore, type ReactNode } from 'react'
import { useZeroLiveRuntime } from '../tm/zeroClient'
import type { LiveZeroRuntime } from '../tm/zeroClientLive'
import {
  mergeSessionQueryRows,
  mobileSessionRoster,
  mobileRecentExitedSessionRoster,
} from '../tm/data/session/queries'
import {
  readPendingSessionChanges,
  reconcilePendingSessionChanges,
  subscribePendingSessionChanges,
  withPendingSessionChanges,
} from '../tm/pendingSessionChanges'
import { isLive } from '../tm/sessionView'
import { SliceStore } from '../tm/sliceStore'
import type { SessionRow } from '../tm/zeroSchema'
import type { LiveQueryView } from '../tm/zero/liveQueryView'
import { cancelScrollUpdate, deferWhileScrolling } from '../tm/zero/scrollUpdates'
import { sessionDetailWindow } from './sessionDetailWindow'
import { summarizeSessionRoster } from './sessionRosterSummary'
import { SessionRosterRows } from './sessionRosterRows'

type RosterRow = { metadata: SessionRow }
type RosterResult = ReturnType<LiveQueryView['getSnapshot']>[1]
type RosterSnapshot = readonly [readonly RosterRow[] | undefined, RosterResult]
const EMPTY: readonly RosterRow[] = []
const EMPTY_COLLECTION = {
  rows: [] as SessionRow[],
  liveRows: [] as SessionRow[],
  recentExitedRows: [] as SessionRow[],
  result: { type: 'unknown' } as RosterResult,
}

type Collection = typeof EMPTY_COLLECTION
type Summary = ReturnType<typeof summarizeSessionRoster<RosterResult>>
const EMPTY_SUMMARY = summarizeSessionRoster(EMPTY_COLLECTION.rows, EMPTY_COLLECTION.result)

class SessionCollection extends SliceStore<{ collection: Collection; summary: Summary }> {
  private indexedRows: Collection['rows'] | undefined
  private index = new Map<string, SessionRow>()

  constructor(collection = EMPTY_COLLECTION) {
    super({
      collection,
      summary: collection === EMPTY_COLLECTION
        ? EMPTY_SUMMARY
        : summarizeSessionRoster(collection.rows, collection.result),
    })
  }

  read = () => this.values.collection
  listen = (listener: () => void) => this.subscribe('collection', listener)
  readSummary = () => this.values.summary
  listenSummary = (listener: () => void) => this.subscribe('summary', listener)
  readIndex = () => {
    const rows = this.values.collection.rows
    if (rows !== this.indexedRows) {
      this.indexedRows = rows
      this.index = new Map(rows.map((row) => [row.id, row]))
    }
    return this.index
  }

  publish(collection: Collection) {
    const previous = this.values.summary
    const next = summarizeSessionRoster(collection.rows, collection.result)
    const summary = previous.count === next.count &&
      previous.result === next.result
      ? previous
      : next
    this.write({ collection, summary })
    this.notify()
  }
}

const SessionRosterContext = createContext<SessionCollection | null>(null)

function rosterProjection(live: LiveZeroRuntime | null) {
  const liveQuery = live?.getView(mobileSessionRoster)
  const recentQuery = live?.getView(mobileRecentExitedSessionRoster)
  const merge = new SessionRosterRows()
  let liveRows: readonly RosterRow[] | undefined
  let recentRows: readonly RosterRow[] | undefined
  let metadata: SessionRow[] = []
  const readRoster = (view: LiveQueryView) => view.getSnapshot() as RosterSnapshot
  return {
    liveQuery,
    recentQuery,
    read(previous: Collection, reconcile: boolean) {
      if (!liveQuery || !recentQuery) return EMPTY_COLLECTION
      const [currentLive = EMPTY, liveResult] = readRoster(liveQuery.view)
      const [currentRecent = EMPTY, recentResult] = readRoster(recentQuery.view)
      if (currentLive !== liveRows || currentRecent !== recentRows) {
        liveRows = currentLive
        recentRows = currentRecent
        metadata = mergeSessionQueryRows(currentLive.map((row) => row.metadata), currentRecent.map((row) => row.metadata))
      }
      const projected = merge.merge(metadata, sessionDetailWindow.getDetailsSnapshot())
      if (reconcile) reconcilePendingSessionChanges(projected)
      const rows = withPendingSessionChanges(projected, readPendingSessionChanges())
      const result = liveResult.type === 'complete' && recentResult.type !== 'complete' ? recentResult : liveResult
      if (rows === previous.rows) return result === previous.result ? previous : { ...previous, result }
      return { rows, liveRows: rows.filter(isLive), recentExitedRows: rows.filter((row) => !isLive(row) && !row.successor_id), result }
    },
  }
}

export function SessionRosterProvider({ children }: { children: ReactNode }) {
  const live = useZeroLiveRuntime()
  const projection = useMemo(() => rosterProjection(live), [live])
  const [store] = useState(() => new SessionCollection(projection.read(EMPTY_COLLECTION, false)))
  useEffect(() => {
    const { liveQuery, recentQuery } = projection
    if (!liveQuery || !recentQuery) {
      store.publish(EMPTY_COLLECTION)
      return
    }
    let immediatePending = false
    let frame: number | undefined
    let active = true
    const publish = () => {
      immediatePending = false
      if (frame !== undefined) cancelAnimationFrame(frame)
      frame = undefined
      if (!active) return
      const previous = store.read()
      const next = projection.read(previous, true)
      if (next !== previous) store.publish(next)
    }
    const publishImmediately = () => {
      if (immediatePending) return
      immediatePending = true
      queueMicrotask(publish)
    }
    // roster and point views can settle in different turns of the same frame.
    const schedule = () => {
      if (immediatePending) return
      if (store.read().result.type !== 'complete') {
        publishImmediately()
        return
      }
      if (deferWhileScrolling(publish)) return
      if (frame === undefined) frame = requestAnimationFrame(publish)
    }
    const stopLive = liveQuery.view.subscribe(schedule, liveQuery.ttl)
    const stopRecent = recentQuery.view.subscribe(schedule, recentQuery.ttl)
    const stopDetails = sessionDetailWindow.subscribeDetails(schedule)
    const stopPending = subscribePendingSessionChanges(publishImmediately)
    publishImmediately()
    return () => {
      active = false
      cancelScrollUpdate(publish)
      if (frame !== undefined) cancelAnimationFrame(frame)
      stopPending()
      stopDetails()
      stopRecent()
      stopLive()
    }
  }, [projection, store])
  return createElement(SessionRosterContext.Provider, { value: store }, children)
}

export function useZeroSessionSource() {
  const roster = useContext(SessionRosterContext)
  if (!roster) throw new Error('useZeroSessions requires SessionRosterProvider')
  return roster
}

export function useZeroSessions() {
  const roster = useZeroSessionSource()
  return useSyncExternalStore(roster.listen, roster.read, roster.read)
}

export function useZeroSessionRuntime() {
  const roster = useZeroSessionSource()
  const summary = useSyncExternalStore(roster.listenSummary, roster.readSummary, roster.readSummary)
  return { summary, subscribe: roster.listen, readIndex: roster.readIndex }
}
