import { One } from 'one'
import { createElement, useCallback, useContext, useEffect, useMemo, useSyncExternalStore, type ReactNode } from 'react'
import { createSliceStoreContext, usePublishedSliceStore, useSlice, useSliceSelector } from '../sliceStore'
import { useSharesByIds } from '../../share/useShare'
import { shareFromInboxItem } from '~/interface/tm/inboxFeedModel'
import { buildFeedEntries, type FeedEntry } from './model'
import { migrateFeedPins, setFeedPinned, useFeedPins } from './pins'
import { markInboxRead } from '../inbox/inboxActions'
import { setFeedCleared } from './cleared'
import { useFeedInboxItems } from '../inbox/useInbox'
import { useMacStartupSettled } from '../macLaunchState'
import type { ShareItem } from '../types'
import type { InboxItemRow } from '../zeroSchema'
import { deepEqual } from '../storeModel'

type FeedState = {
  entries: FeedEntry[]
  // while older rows remain unloaded, the oldest card time a paged list shows.
  since: number | undefined
  loadMore: (() => void) | undefined
  loaded: boolean
  layoutReady: boolean
}

const FeedContext = createSliceStoreContext<FeedState>()

function useFeedValue() {
  const startupSettled = useMacStartupSettled()
  const { rows: inbox, result, since, loadMore, focusLoaded } = useFeedInboxItems(startupSettled)
  const { sharesById, settled: sharesSettled } = useFeedShares(inbox, startupSettled)
  const pins = useFeedPins()
  const entries = useMemo(
    () => buildFeedEntries({
      inbox,
      shareFromInbox: (row) => shareFromInboxItem(row, sharesById),
      pins,
    }),
    [inbox, pins, sharesById],
  )
  const loaded = result?.type === 'complete'
  const layoutReady = (loaded || result?.type === 'error') && sharesSettled
  useEffect(() => {
    if (loaded && focusLoaded) migrateFeedPins(pins, entries)
  }, [entries, focusLoaded, loaded, pins])
  return useMemo(() => ({ entries, since, loadMore, loaded, layoutReady }), [entries, loadMore, loaded, layoutReady, since])
}

// the share rows behind the feed's inbox rows, read by id so the feed does not
// hold the share screen's whole window.
function useFeedShares(inbox: readonly InboxItemRow[], enabled: boolean) {
  const ids = useMemo(() => {
    if (!enabled) return []
    const out = new Set<string>()
    for (const row of inbox) {
      const id = row.payload?.share_id
      if (id && (row.kind === 'share' || row.kind === 'question')) out.add(id)
    }
    return [...out].sort()
  }, [enabled, inbox])
  const { items, result } = useSharesByIds(ids)
  const sharesById: ReadonlyMap<string, ShareItem> = useMemo(() => new Map(items.map((item) => [item.id, item])), [items])
  return { sharesById, settled: items.length === ids.length || result.type !== 'unknown' }
}

// one subscriber for the inbox and share queries. the provider re-renders
// on those ticks; only readers re-render, and only when the entry list changes.
export function FeedProvider({ children }: { children: ReactNode }) {
  const store = usePublishedSliceStore(useFeedValue())
  return createElement(FeedContext.Provider, { value: store }, children)
}

export function useFeed() {
  return { entries: useSlice(FeedContext, 'entries', 'useFeed must be used within FeedProvider') }
}

export function useFeedEntry(key: string) {
  const selectEntry = useCallback((entries: FeedEntry[]) =>
    entries.find((entry) => entry.key === key) ?? entries.find((entry) => entry.legacyAgentKey === key),
  [key])
  return useSliceSelector(FeedContext, 'entries', selectEntry, 'useFeedEntry must be used within FeedProvider', deepEqual)
}

const noopUnsubscribe = () => {}

export function useFeedState(enabled = true): FeedState {
  const store = useContext(FeedContext.store)
  if (!store) throw new Error('useFeedState must be used within FeedProvider')
  const [subscribe, read] = useMemo(() => {
    let cached = store.values
    const subscribeAll = (listener: () => void) => {
      if (!enabled || !store.subscribe) return noopUnsubscribe
      const unsubEntries = store.subscribe('entries', listener)
      const unsubSince = store.subscribe('since', listener)
      const unsubLoadMore = store.subscribe('loadMore', listener)
      const unsubLoaded = store.subscribe('loaded', listener)
      const unsubLayoutReady = store.subscribe('layoutReady', listener)
      return () => {
        unsubEntries()
        unsubSince()
        unsubLoadMore()
        unsubLoaded()
        unsubLayoutReady()
      }
    }
    const readState = () => {
      if (enabled) cached = store.values
      return cached
    }
    return [subscribeAll, readState] as const
  }, [enabled, store])
  return useSyncExternalStore(subscribe, read, read)
}

// save for later: pins the entry so it appears in Saved (and the Saved PiP deck when enabled).
export function saveFeedEntry(key: string, entry?: FeedEntry) {
  setFeedPinned(key, true, entry?.inboxIds)
  if (entry) markInboxRead(entry.unreadInboxIds)
  void One.Haptics.impact('soft')
}

export function clearFeedEntry(key: string, entry?: FeedEntry) {
  setFeedCleared(key)
  if (entry) markInboxRead(entry.unreadInboxIds)
}
