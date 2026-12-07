import type { MessageRow } from '../tm/zeroSchema'
import type { ApiTimeline } from '../tm/api'
import { appendTimelineEntries, compareTimelineEntry, isAuxiliaryTimelineEntry, mergeTimelineEntriesByIdSeq } from './timelineModel'

export type SelectedMessageWindow = {
  sessionId: string | undefined
  limit: number
  anchor?: { newestSeq: number; oldestSeq: number; count: number }
}

type RetainedAnchorEntry = {
  sessionId: string | undefined
  pageSize: number
  anchor: SelectedMessageWindow['anchor']
}

const retainedAnchors = new Map<symbol, RetainedAnchorEntry>()

export function getRetainedWindowAnchor(
  scope: symbol,
  sessionId: string | undefined,
  pageSize: number,
): SelectedMessageWindow['anchor'] {
  const entry = retainedAnchors.get(scope)
  return entry && entry.sessionId === sessionId && entry.pageSize === pageSize ? entry.anchor : undefined
}

export function setRetainedWindowAnchor(
  scope: symbol,
  sessionId: string | undefined,
  pageSize: number,
  anchor: SelectedMessageWindow['anchor'],
) {
  if (!anchor) retainedAnchors.delete(scope)
  else retainedAnchors.set(scope, { sessionId, pageSize, anchor })
}

export function clearRetainedWindowAnchor(scope: symbol) {
  retainedAnchors.delete(scope)
}

// rows the query reads past the window, so one sync delivering several new rows
// still holds the oldest shown row while the window grows to keep it.
// quantize the query limit in steps so incremental arrivals (+1 to limit) keep
// the same Zero subscription instead of tearing down and re-creating it per row.
const MESSAGE_WINDOW_HEADROOM = 12
const MESSAGE_WINDOW_QUERY_STEP = 40

export function messageWindowQueryLimit(limit: number) {
  return Math.ceil((limit + MESSAGE_WINDOW_HEADROOM) / MESSAGE_WINDOW_QUERY_STEP) * MESSAGE_WINDOW_QUERY_STEP
}

export function retainedMessageWindow(
  window: SelectedMessageWindow,
  rows: readonly MessageRow[],
  complete: boolean,
  maxRows: number,
) {
  const { anchor } = window
  let arrivals = 0
  let retained = 0
  if (anchor) {
    while (arrivals < rows.length && rows[arrivals]!.seq > anchor.newestSeq) arrivals++
    retained = arrivals
    while (retained < rows.length && rows[retained]!.seq >= anchor.oldestSeq) retained++
  }
  // filling gaps in a cached page adds older rows but does not displace the page with new arrivals.
  const limit = Math.max(window.limit, Math.min(retained, (anchor?.count ?? 0) + arrivals, maxRows))
  const count = Math.min(limit, rows.length)
  const oldest = rows[count - 1]
  const grew = messageWindowQueryLimit(limit) > messageWindowQueryLimit(window.limit)
  if (complete && oldest && !grew &&
    (!anchor || oldest.seq !== anchor.oldestSeq || count - arrivals > anchor.count)) {
    return { limit, anchor: { newestSeq: rows[0]!.seq, oldestSeq: oldest.seq, count } }
  }
  return { limit, anchor }
}

export type SelectedTimelineWindow = {
  sessionId: string
  entries: ApiTimeline['entries']
  auxCursor?: string
  nextSeq: number
  hasMore: boolean
}

export function initialSelectedMessageWindow(
  selectedSessionId: string | undefined,
  pageSize: number,
  cachedRows = 0,
): SelectedMessageWindow {
  return {
    sessionId: selectedSessionId,
    limit: Math.max(pageSize, cachedRows),
  }
}

export function selectedMessageRowsForDisplay(
  zeroRowsLatestFirst: readonly MessageRow[] | undefined,
  limit: number
): readonly MessageRow[] {
  return zeroRowsLatestFirst ? zeroRowsLatestFirst.slice(0, limit).reverse() : EMPTY_MESSAGE_ROWS
}

export function selectedMessageWindowHasMore({
  selectedSessionId,
  zeroRowCount,
  conversationLimit,
  maxRows,
}: {
  selectedSessionId: string | undefined
  zeroRowCount: number
  conversationLimit: number
  maxRows: number
}) {
  return !!selectedSessionId && zeroRowCount > conversationLimit && conversationLimit < maxRows
}

export function selectedMessageWindowLoadingOlder({
  loadingOlderLimit,
  conversationLimit,
  resultType,
}: {
  loadingOlderLimit: number | undefined
  conversationLimit: number
  resultType: string | undefined
}) {
  return (
    loadingOlderLimit !== undefined &&
    loadingOlderLimit === conversationLimit &&
    resultType !== 'complete' &&
    resultType !== 'error'
  )
}

export function growSelectedMessageWindow({
  current,
  selectedSessionId,
  pageSize,
  maxRows,
}: {
  current: SelectedMessageWindow
  selectedSessionId: string | undefined
  pageSize: number
  maxRows: number
}): SelectedMessageWindow {
  const currentLimit = current.sessionId === selectedSessionId ? current.limit : pageSize
  return {
    sessionId: selectedSessionId,
    limit: Math.min(currentLimit + pageSize, maxRows),
  }
}

export function applySelectedTimelineSnapshot({
  current,
  sessionId,
  limit,
  timeline,
}: {
  current: SelectedTimelineWindow | undefined
  sessionId: string
  limit: number
  timeline: ApiTimeline
}): SelectedTimelineWindow {
  const snapshot = timeline.entries.length > limit
    ? timeline.entries.slice(-limit)
    : timeline.entries
  const liveTail = current?.sessionId === sessionId
    ? current.entries.filter((entry) => entry.seq > timeline.next_seq)
    : []
  const entries = appendTimelineEntries([...snapshot], liveTail).slice(-limit)
  return {
    sessionId,
    entries,
    auxCursor: timeline.aux_cursor ?? undefined,
    nextSeq: Math.max(
      timeline.next_seq,
      current?.sessionId === sessionId ? current.nextSeq : 0,
      entries.at(-1)?.seq ?? 0,
    ),
    hasMore: timeline.entries.length > limit,
  }
}

export function applySelectedTimelineDelta({
  current,
  sessionId,
  limit,
  timeline,
}: {
  current: SelectedTimelineWindow
  sessionId: string
  limit: number
  timeline: ApiTimeline
}): SelectedTimelineWindow {
  if (current.sessionId !== sessionId) return current
  const auxCursor = timeline.aux_cursor ?? undefined
  const retainedIds = new Set(current.entries.map((entry) => entry.id))
  const durable = timeline.entries.filter((entry) =>
    !isAuxiliaryTimelineEntry(entry) && (entry.seq > current.nextSeq || retainedIds.has(entry.id))
  )
  let appended = durable.length ? mergeTimelineEntriesByIdSeq(current.entries, durable) : current.entries
  if (!auxCursor || auxCursor !== current.auxCursor) {
    const previousItems = current.entries.filter(isAuxiliaryTimelineEntry)
    const oldest = appended.length >= limit ? appended[0] : undefined
    const items = timeline.entries.filter((entry) => isAuxiliaryTimelineEntry(entry) && (!oldest || compareTimelineEntry(entry, oldest) >= 0))
    if (previousItems.length !== items.length || items.some((entry, index) => {
      const previous = previousItems[index]
      return entry.id !== previous.id || entry.seq !== previous.seq || entry.ts_ms !== previous.ts_ms || entry.text !== previous.text
    })) {
      appended = [...appended.filter((entry) => !isAuxiliaryTimelineEntry(entry)), ...items].sort(compareTimelineEntry)
    }
  }
  const entries = appended.length > limit ? appended.slice(-limit) : appended
  const nextSeq = Math.max(current.nextSeq, timeline.next_seq, entries.at(-1)?.seq ?? 0)
  if (entries === current.entries && nextSeq === current.nextSeq && auxCursor === current.auxCursor) return current
  return {
    sessionId,
    entries,
    nextSeq,
    auxCursor,
    hasMore: current.hasMore,
  }
}

const EMPTY_MESSAGE_ROWS: readonly MessageRow[] = Object.freeze([])

// the query is scoped by session id. zero can still hand the previous query's
// rows across for a frame after the id changes. those rows must not publish
// into the chat that was just selected.
export function rowsForSession(
  rows: readonly MessageRow[] | undefined,
  sessionId: string | undefined,
): readonly MessageRow[] {
  if (!sessionId) return EMPTY_MESSAGE_ROWS
  if (!rows || rows.length === 0) return rows ?? EMPTY_MESSAGE_ROWS
  for (let index = 0; index < rows.length; index++) {
    if (rows[index]?.session_id !== sessionId) {
      const matched = rows.filter((row) => row.session_id === sessionId)
      return matched.length > 0 ? matched : EMPTY_MESSAGE_ROWS
    }
  }
  return rows
}

// a local newest page is already the chat. waiting until zero marks the query
// complete is what left a short cached chat on the spinner. any local row
// publishes. an empty window still waits, unless the read has stalled.
export function shouldPublishSelectedTimeline({
  queryComplete,
  localRowCount,
  stalled,
}: {
  queryComplete: boolean
  localRowCount: number
  stalled: boolean
}): boolean {
  return queryComplete || localRowCount > 0 || stalled
}
