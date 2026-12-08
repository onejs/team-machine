import { useCallback, useMemo, useState } from 'react'
import { useSharesByIds } from '../../share/useShare'
import {
  allInboxItems,
  inboxItemById,
  inboxItemsForFeedFocus,
  recentInboxItemsByKinds,
  unreadInboxItems,
} from '../data/inbox_item/queries'
import { useHeldFeedSessions } from '../feed/focus'
import { FEED_INBOX_KINDS } from '../feed/model'
import { useFeedPins } from '../feed/pins'
import { useQuery } from '../zeroClient'
import type { InboxItemRow } from '../zeroSchema'
import { useFixtureRows } from '../conformanceScenarioContext'
const EMPTY_INBOX_ROWS: readonly InboxItemRow[] = Object.freeze([])
const COMPLETE_RESULT = Object.freeze({ type: 'complete' as const })

const FEED_PAGE = 80
const FEED_UNREAD_WINDOW = 200
const FEED_UNREAD = { kinds: FEED_INBOX_KINDS, limit: FEED_UNREAD_WINDOW }

export function useInboxItems(enabled = true) {
  const [rows, result] = useQuery(allInboxItems, undefined, { enabled })
  const stableRows = rows ?? EMPTY_INBOX_ROWS
  const fixtureRows = useFixtureRows()
  return useMemo(
    () => fixtureRows
      ? { rows: fixtureRows.inboxItems, result: COMPLETE_RESULT }
      : { rows: stableRows, result },
    [fixtureRows, result, stableRows],
  )
}

export function useInboxItem(id: string | undefined) {
  const [row, result] = useQuery(inboxItemById, { id: id || '' }, { enabled: !!id })
  const fixtureRows = useFixtureRows()
  return useMemo(
    () => fixtureRows
      ? { row: id ? fixtureRows.inboxItems.find((item) => item.item_id === id) : undefined, result: COMPLETE_RESULT }
      : { row, result },
    [fixtureRows, id, result, row],
  )
}

export function useFeedInboxItems(enabled = true) {
  const focus = useFeedFocus(enabled)
  const [pages, setPages] = useState(1)
  const limit = FEED_PAGE * pages
  const recent = useMemo(() => ({ kinds: FEED_INBOX_KINDS, limit }), [limit])
  const [recentRows, recentResult] = useQuery(recentInboxItemsByKinds, recent, { enabled })
  // saved, scoped and unread shares can be older than the recent page.
  const [unreadRows, unreadResult] = useQuery(unreadInboxItems, FEED_UNREAD, { enabled })
  const focusEnabled = enabled && (focus.session_ids.length > 0 || focus.item_ids.length > 0 || focus.include_sessionless)
  const [focusRows, focusResult] = useQuery(inboxItemsForFeedFocus, focus, { enabled: focusEnabled })
  const fixtureRows = useFixtureRows()
  const stableRows = useMemo(
    () => fixtureRows
      ? fixtureRows.inboxItems.filter((row) => FEED_INBOX_KINDS.includes(row.kind))
      : mergeInboxRows([recentRows, unreadRows, focusRows]),
    [fixtureRows, focusRows, recentRows, unreadRows],
  )
  const result = recentResult?.type === 'complete' ? unreadResult : recentResult
  const since = fixtureRows || (recentRows?.length ?? 0) < limit ? undefined : recentRows?.at(-1)?.last_repeat_ms
  const loadMore = useCallback(() => setPages((current) => current === pages ? current + 1 : current), [pages])
  const loaded = !!fixtureRows || result?.type === 'complete'
  const focusLoaded = !!fixtureRows || !focusEnabled || focusResult?.type === 'complete'
  const nextPage = loaded && since !== undefined ? loadMore : undefined
  return useMemo(
    () => ({ rows: stableRows, result: fixtureRows ? COMPLETE_RESULT : result, since, loadMore: nextPage, focusLoaded }),
    [fixtureRows, focusLoaded, nextPage, result, since, stableRows],
  )
}

// older pins only know the share ID. the edge cannot match it inside a sealed
// inbox payload, so load those shares' sessions until their pins carry row IDs.
function useFeedFocus(enabled = true) {
  const pins = useFeedPins()
  const held = useHeldFeedSessions()
  const pinnedShareIds = useMemo(
    () => enabled
      ? [...pins].flatMap(([key, pin]) =>
          key.startsWith('share:') && !pin.inboxIds?.length ? [key.slice('share:'.length)] : [],
        ).sort()
      : [],
    [enabled, pins],
  )
  const { rows: pinnedShares } = useSharesByIds(pinnedShareIds)
  return useMemo(() => {
    const sessions = new Set(held)
    // an inbox-only share is keyed by its inbox row
    const items = new Set(pinnedShareIds)
    let includeSessionless = false
    for (const [key, pin] of pins) {
      for (const id of pin.inboxIds ?? []) items.add(id)
      if (key.startsWith('agent:thread:')) includeSessionless = true
      else if (key.startsWith('agent:')) sessions.add(key.slice('agent:'.length))
      else if (key.startsWith('question:')) items.add(key.slice('question:'.length))
      else if (key.startsWith('text:')) items.add(key.slice('text:'.length))
    }
    for (const share of pinnedShares) if (share.session_id) sessions.add(share.session_id)
    return {
      kinds: FEED_INBOX_KINDS,
      session_ids: [...sessions].sort(),
      item_ids: [...items].sort(),
      include_sessionless: includeSessionless,
    }
  }, [held, pinnedShareIds, pinnedShares, pins])
}

function mergeInboxRows(lists: readonly (readonly InboxItemRow[] | undefined)[]): readonly InboxItemRow[] {
  const byId = new Map<string, InboxItemRow>()
  for (const list of lists) for (const row of list ?? EMPTY_INBOX_ROWS) byId.set(row.item_id, row)
  if (byId.size === 0) return EMPTY_INBOX_ROWS
  return [...byId.values()].sort((a, b) => b.last_repeat_ms - a.last_repeat_ms || a.item_id.localeCompare(b.item_id))
}
