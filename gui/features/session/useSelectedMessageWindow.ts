import { startTransition, useEffect, useEffectEvent, useMemo, useRef, useState } from 'react'
import type { ApiWsEvent } from '../tm/api'
import { MESSAGE_PAGE } from '../tm/storeConfig'
import { useZeroReadState } from '../tm/zero/zeroReadState'
import { useStableCallback } from '~/interface/tm/useStableCallback'
import { useSessionMessages } from './useSession'
import {
  clearRetainedWindowAnchor,
  getRetainedWindowAnchor,
  growSelectedMessageWindow,
  initialSelectedMessageWindow,
  retainedMessageWindow,
  messageWindowQueryLimit,
  rowsForSession,
  selectedMessageRowsForDisplay,
  selectedMessageWindowHasMore,
  selectedMessageWindowLoadingOlder,
  setRetainedWindowAnchor,
} from './selectedMessageWindowModel'
import { PENDING_EDGE_TIMELINE_RESULT, startEdgeTimeline, type EdgeTimelineLoad } from './edgeTimeline'
import { messageRowsToTimelineEntries } from './timelineModel'

type UseSelectedMessageWindowOptions = {
  onSessionFrame: (frame: ApiWsEvent) => void
  selectedSessionId?: string
  fixtureOnly: boolean
  edgeMode: boolean
  streamActive: boolean
  pageSize: number
  cachedRows: number
  maxRows: number
  opening?: boolean
}

export function useSelectedMessageWindow({
  onSessionFrame,
  selectedSessionId,
  fixtureOnly,
  edgeMode,
  streamActive,
  pageSize,
  cachedRows,
  maxRows,
  opening,
}: UseSelectedMessageWindowOptions) {
  const firstLimit = opening ? pageSize : Math.min(pageSize, MESSAGE_PAGE)
  const initialLimit = initialSelectedMessageWindow(
    selectedSessionId,
    firstLimit,
    Math.min(cachedRows, maxRows),
  ).limit
  const [anchorScope] = useState(() => Symbol('selected-message-window'))
  const [grownWindow, setGrownWindow] = useState<{
    sessionId: string | undefined
    pageSize: number
    limit: number
    loadingOlderLimit: number | undefined
  }>()
  const activeGrown =
    grownWindow &&
    grownWindow.sessionId === selectedSessionId &&
    grownWindow.pageSize === pageSize &&
    (!opening || grownWindow.limit >= firstLimit)
      ? grownWindow
      : undefined
  const conversationWindow = {
    sessionId: selectedSessionId,
    limit: activeGrown?.limit ?? initialLimit,
    anchor: getRetainedWindowAnchor(anchorScope, selectedSessionId, pageSize),
    pageSize,
    loadingOlderLimit: activeGrown?.loadingOlderLimit,
  }
  const [edgeTimeline, setEdgeTimeline] = useState<EdgeTimelineLoad>()

  const { rows: zeroRows, result: zeroResult } = useSessionMessages(
    !fixtureOnly && !edgeMode ? selectedSessionId : undefined,
    messageWindowQueryLimit(conversationWindow.limit),
  )
  const scopedRows = useMemo(
    () => rowsForSession(zeroRows, selectedSessionId),
    [selectedSessionId, zeroRows],
  )
  const { limit: conversationLimit, anchor } = edgeMode ? conversationWindow : retainedMessageWindow(
    conversationWindow, scopedRows, zeroResult?.type === 'complete', maxRows,
  )
  const queryBucketGrew =
    messageWindowQueryLimit(conversationLimit) > messageWindowQueryLimit(conversationWindow.limit)
  useEffect(() => {
    return () => clearRetainedWindowAnchor(anchorScope)
  }, [anchorScope])
  useEffect(() => {
    setRetainedWindowAnchor(anchorScope, selectedSessionId, pageSize, anchor)
    if (!queryBucketGrew) return
    startTransition(() => {
      setGrownWindow((current) => {
        const baseLimit =
          current && current.sessionId === selectedSessionId && current.pageSize === pageSize
            ? current.limit
            : initialLimit
        if (messageWindowQueryLimit(conversationLimit) <= messageWindowQueryLimit(baseLimit)) {
          return current
        }
        return {
          sessionId: selectedSessionId,
          pageSize,
          limit: Math.max(baseLimit, conversationLimit),
          loadingOlderLimit: current && current.sessionId === selectedSessionId ? current.loadingOlderLimit : undefined,
        }
      })
    })
  }, [anchor, anchorScope, conversationLimit, initialLimit, pageSize, queryBucketGrew, selectedSessionId])
  const zeroDisplayRows = useMemo(
    () => selectedMessageRowsForDisplay(scopedRows, conversationLimit),
    [conversationLimit, scopedRows],
  )
  const zeroEntries = useMemo(
    () => messageRowsToTimelineEntries(zeroDisplayRows),
    [zeroDisplayRows],
  )

  const readLimit = useEffectEvent(() => conversationLimit)
  const readStreamActive = useEffectEvent(() => streamActive)
  const dispatchFrame = useEffectEvent(onSessionFrame)
  const edgeReader = useRef<ReturnType<typeof startEdgeTimeline> | undefined>(undefined)
  useEffect(() => {
    if (fixtureOnly || !edgeMode || !selectedSessionId) return
    const reader = startEdgeTimeline({
      sessionId: selectedSessionId,
      pageSize,
      conversationLimit: readLimit(),
      streamActive: readStreamActive(),
      onSessionFrame: dispatchFrame,
      setEdgeTimeline,
    })
    edgeReader.current = reader
    return () => {
      edgeReader.current = undefined
      reader.dispose()
    }
  }, [edgeMode, fixtureOnly, pageSize, selectedSessionId])
  useEffect(() => {
    edgeReader.current?.setLimit(conversationLimit)
  }, [conversationLimit])
  useEffect(() => {
    edgeReader.current?.setLive(streamActive)
  }, [streamActive])

  const activeEdgeTimeline =
    edgeMode && selectedSessionId && edgeTimeline?.sessionId === selectedSessionId
      ? edgeTimeline
      : undefined
  const entries = edgeMode ? activeEdgeTimeline?.window?.entries ?? [] : zeroEntries
  const result = edgeMode
    ? (activeEdgeTimeline?.limit === conversationLimit ? activeEdgeTimeline.result : PENDING_EDGE_TIMELINE_RESULT)
    : zeroResult
  const moreAvailable = edgeMode
    ? !!activeEdgeTimeline?.window?.hasMore && conversationLimit < maxRows
    : selectedMessageWindowHasMore({
        selectedSessionId,
        zeroRowCount: scopedRows.length,
        conversationLimit,
        maxRows,
      })
  const { loadingOlderLimit } = conversationWindow
  const awaitingOlder = selectedMessageWindowLoadingOlder({
    loadingOlderLimit,
    conversationLimit,
    resultType: result?.type,
  })
  const olderRead = useZeroReadState({
    complete: !awaitingOlder,
    hasRows: false,
    awaiting: awaitingOlder,
    readKey: `${selectedSessionId}:${conversationLimit}`,
  })
  const loadingOlder = olderRead === 'loading'

  useEffect(() => {
    if (loadingOlderLimit !== undefined && olderRead !== 'loading') {
      startTransition(() => {
        setGrownWindow((current) =>
          current && current.sessionId === selectedSessionId && current.loadingOlderLimit === loadingOlderLimit
            ? { ...current, loadingOlderLimit: undefined }
            : current,
        )
      })
    }
  }, [loadingOlderLimit, olderRead, selectedSessionId])

  // stable: it rides the commands context, so a new identity on every switch or
  // query completion re-rendered every commands consumer (the whole overview)
  const loadOlder = useStableCallback(() => {
    if (!moreAvailable || result?.type !== 'complete') return
    startTransition(() => {
      setGrownWindow((current) => {
        const currentLimit =
          current && current.sessionId === selectedSessionId && current.pageSize === pageSize
            ? current.limit
            : initialLimit
        if (currentLimit > conversationLimit) return current
        const base = { sessionId: selectedSessionId, limit: conversationLimit }
        const grown = growSelectedMessageWindow({ current: base, selectedSessionId, pageSize, maxRows })
        if (grown.limit <= conversationLimit) return current
        return {
          sessionId: selectedSessionId,
          pageSize,
          limit: grown.limit,
          loadingOlderLimit: grown.limit,
        }
      })
    })
  })

  return {
    entries,
    result,
    nextSeq: edgeMode
      ? activeEdgeTimeline?.window?.nextSeq ?? 0
      : zeroEntries.at(-1)?.seq ?? 0,
    hasMore: loadingOlder || (moreAvailable && result?.type === 'complete'),
    loadingOlder,
    loadOlder,
  }
}
