import { useMemo } from 'react'

import { useQuery } from '../tm/zeroClient'
import { shares, sharesByIds, sharesBySession, SHARE_WINDOW, urlShares } from '../tm/data/share/queries'
import type { ShareItemRow } from '../tm/zeroSchema'
import { useCachedShareItems } from './shareCache'
import { shareItemsFromRows } from './shareItems'
import { useFixtureRows } from '../tm/conformanceScenarioContext'

const EMPTY_SHARE_ROWS: readonly ShareItemRow[] = Object.freeze([])
const COMPLETE_RESULT = Object.freeze({ type: 'complete' as const })
const URL_SHARE_WINDOW = 200

export function useShares() {
  const [rows, result] = useQuery(shares, { limit: SHARE_WINDOW })
  const fixtureRows = useFixtureRows()
  const stableRows = fixtureRows?.shareItems ?? rows ?? EMPTY_SHARE_ROWS
  const liveItems = useMemo(() => shareItemsFromRows(stableRows), [stableRows])
  const cachedItems = useCachedShareItems(liveItems)
  const items = fixtureRows ? liveItems : cachedItems
  return useMemo(
    () => ({ rows: stableRows, items, result: fixtureRows ? COMPLETE_RESULT : result }),
    [fixtureRows, stableRows, items, result],
  )
}

export function useUrlShares() {
  const [rows] = useQuery(urlShares, { limit: URL_SHARE_WINDOW })
  const fixtureRows = useFixtureRows()
  const stableRows = fixtureRows
    ? fixtureRows.shareItems.filter((row) => row.kind === 'url')
    : rows ?? EMPTY_SHARE_ROWS
  return useMemo(() => shareItemsFromRows(stableRows), [stableRows])
}

export function useSessionShares(sessionId: string | undefined) {
  const [rows, result] = useQuery(
    sharesBySession,
    { session_id: sessionId || '' },
    { enabled: !!sessionId }
  )
  const fixtureRows = useFixtureRows()
  const stableRows = fixtureRows
    ? fixtureRows.shareItems.filter((row) => row.session_id === sessionId)
    : rows ?? EMPTY_SHARE_ROWS
  const liveItems = useMemo(() => shareItemsFromRows(stableRows), [stableRows])
  const cachedItems = useCachedShareItems(liveItems, sessionId)
  const items = fixtureRows ? liveItems : cachedItems
  return useMemo(
    () => ({ rows: stableRows, items, result: fixtureRows ? COMPLETE_RESULT : result }),
    [fixtureRows, stableRows, items, result],
  )
}

export function useSharesByIds(shareIds: readonly string[]) {
  const ids = useMemo(() => [...shareIds], [shareIds])
  const requestedIds = useMemo(() => new Set(ids), [ids])
  const [rows, result] = useQuery(
    sharesByIds,
    { share_ids: ids },
    { enabled: ids.length > 0 }
  )
  const fixtureRows = useFixtureRows()
  const stableRows = fixtureRows
    ? fixtureRows.shareItems.filter((row) => requestedIds.has(row.share_id))
    : rows ?? EMPTY_SHARE_ROWS
  const liveItems = useMemo(() => shareItemsFromRows(stableRows), [stableRows])
  const cachedItems = useCachedShareItems(liveItems)
  const sourceItems = fixtureRows ? liveItems : cachedItems
  const items = useMemo(
    () => sourceItems.filter((item) => requestedIds.has(item.id)),
    [requestedIds, sourceItems]
  )
  return useMemo(
    () => ({ rows: stableRows, items, result: fixtureRows ? COMPLETE_RESULT : result }),
    [fixtureRows, stableRows, items, result],
  )
}
