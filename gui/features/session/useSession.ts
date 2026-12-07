import { useCallback, useMemo } from 'react'
import { useZeroSessionSource, useZeroSessions } from './useSessionCollection'
export { useZeroSessions } from './useSessionCollection'

import { preload, useQuery, useSingularQueryWithEquality } from '../tm/zeroClient'
import { zeroClientAvailable } from '../tm/zeroClientGate'
import { MESSAGE_PAGE } from '../tm/storeConfig'
import { useFixtureRows } from '../tm/conformanceScenarioContext'
import { sessionById } from '../tm/data/session/queries'
import { messagesBySession } from '../tm/data/message/queries'
import { messageWindowQueryLimit } from './selectedMessageWindowModel'
import { summaryChunksBySession } from '../tm/data/summaryChunk/queries'
import { usePendingSessionChanges, withPendingSessionChanges } from '../tm/pendingSessionChanges'
import { isLive } from '../tm/sessionView'
import type { MessageRow, SessionRow, SummaryChunkRow } from '../tm/zeroSchema'

const EMPTY_MESSAGE_ROWS: readonly MessageRow[] = Object.freeze([])
const EMPTY_SUMMARY_CHUNK_ROWS: readonly SummaryChunkRow[] = Object.freeze([])
const COMPLETE_RESULT = Object.freeze({ type: 'complete' as const })

// a fixture build serves its own session rows in place of Zero's, split the way
// the Zero collection is.
export function sessionsWithFixture(
  zeroRows: ReturnType<typeof useZeroSessions>,
  fixtureRows: ReturnType<typeof useFixtureRows>,
) {
  if (!fixtureRows) return zeroRows
  const liveRows: SessionRow[] = []
  const recentExitedRows: SessionRow[] = []
  for (const row of fixtureRows.sessions) {
    if (isLive(row)) liveRows.push(row)
    else recentExitedRows.push(row)
  }
  return {
    rows: fixtureRows.sessions,
    liveRows,
    recentExitedRows,
    result: COMPLETE_RESULT,
  }
}

export function useSessions() {
  const zeroRows = useZeroSessions()
  const fixtureRows = useFixtureRows()
  return useMemo(() => sessionsWithFixture(zeroRows, fixtureRows), [fixtureRows, zeroRows])
}

// the current rows on demand, for a press that needs them without re-rendering on every session change
export function useSessionsReader() {
  const roster = useZeroSessionSource()
  const fixtureRows = useFixtureRows()
  return useCallback(() => sessionsWithFixture(roster.read(), fixtureRows).rows, [fixtureRows, roster])
}

function useZeroSession(id: string | undefined) {
  const [row, result] = useQuery(
    sessionById,
    { id: id || '' },
    { enabled: !!id, ttl: '1m' }
  )
  const pending = usePendingSessionChanges()
  return useMemo(() => ({ session: row && withPendingSessionChanges([row], pending)[0], result }), [pending, row, result])
}

export function useSession(id: string | undefined) {
  const zeroSession = useZeroSession(id)
  const fixtureRows = useFixtureRows()
  return useMemo(
    () =>
      fixtureRows
        ? {
            session: id
              ? fixtureRows.sessions.find((session) => session.id === id)
              : undefined,
            result: COMPLETE_RESULT,
          }
        : zeroSession,
    [fixtureRows, id, zeroSession],
  )
}

function sameSessionLiveState(previous: SessionRow | undefined, next: SessionRow | undefined) {
  return Boolean(previous && isLive(previous)) === Boolean(next && isLive(next))
}

export function useSessionIsLive(id: string | undefined): boolean | undefined {
  const fixtureRows = useFixtureRows()
  const [row] = useSingularQueryWithEquality<SessionRow, { id: string }>(
    sessionById,
    { id: id || '' },
    { enabled: !!id && !fixtureRows, ttl: '1m' },
    sameSessionLiveState,
  )
  if (!id) return undefined
  if (fixtureRows) {
    const matched = fixtureRows.sessions.find((session) => session.id === id)
    return matched ? isLive(matched) : undefined
  }
  return row ? isLive(row) : undefined
}

const sameSessionMachine = (previous: SessionRow | undefined, next: SessionRow | undefined) =>
  previous?.machine_id === next?.machine_id

export function useSessionMachineId(id: string | undefined) {
  const fixtureRows = useFixtureRows()
  const [row] = useSingularQueryWithEquality<SessionRow, { id: string }>(
    sessionById,
    { id: id || '' },
    { enabled: !!id && !fixtureRows, ttl: '1m' },
    sameSessionMachine,
  )
  return fixtureRows ? fixtureRows.sessions.find((session) => session.id === id)?.machine_id : row?.machine_id
}

export function useSessionMessages(sessionId: string | undefined, limit?: number) {
  const [rows, result] = useQuery(
    messagesBySession,
    { session_id: sessionId || '', limit },
    // keep recently-viewed conversations warm briefly so re-entry is instant
    // without pinning dozens of native Zero watches in iOS memory.
    { enabled: !!sessionId, ttl: '1m' }
  )
  const stableRows = rows ?? EMPTY_MESSAGE_ROWS
  return useMemo(() => ({ rows: stableRows, result }), [stableRows, result])
}

// warms the window a newly selected chat opens with (useSelectedMessageWindow
// asks for one page and its headroom), so a row's press-in has the rows local by the
// time the release selects it. a released preload stays recent and synced, so
// the chat's own query picks it up without another fetch.
// before the Zero client exists (a cold start, a reconnect, a fixture build)
// there is nothing to warm and limesync throws, which broke the row's press
// into a long press. the chat's own query loads once the client is up.
export function preloadSessionMessages(sessionId: string): (() => void) | undefined {
  if (!zeroClientAvailable()) return
  return preload(messagesBySession, { session_id: sessionId, limit: messageWindowQueryLimit(MESSAGE_PAGE) }, { ttl: 45_000 }).cleanup
}

export function useSessionSummaryChunks(sessionId: string | undefined) {
  const [rows, result] = useQuery(
    summaryChunksBySession,
    { session_id: sessionId || '' },
    { enabled: !!sessionId, ttl: '1m' },
  )
  const stableRows = rows ?? EMPTY_SUMMARY_CHUNK_ROWS
  return useMemo(() => ({ rows: stableRows, result }), [stableRows, result])
}
