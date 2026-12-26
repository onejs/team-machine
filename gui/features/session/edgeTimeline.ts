import type { Dispatch, SetStateAction } from 'react'
import type { ApiTimeline, ApiWsEvent } from '../tm/api'
import { fetchActiveCloudSessionJSON, openActiveCloudConversationSocket } from '../tm/cloud/cloudConnectionRuntime'
import { recordDiagnosticEvent } from '../tm/diagnostics'
import {
  applySelectedTimelineDelta,
  applySelectedTimelineSnapshot,
  type SelectedTimelineWindow,
} from './selectedMessageWindowModel'
import { isAuxiliaryTimelineEntry } from './timelineModel'

const EDGE_TIMELINE_COALESCE_MS = 250
const EDGE_TIMELINE_RETRY_MS = 2_000
export const PENDING_EDGE_TIMELINE_RESULT = Object.freeze({ type: 'pending' as const })

type QueryResultLike =
  | { type: 'pending' | 'complete' }
  | { type: 'error'; error: unknown }

export type EdgeTimelineLoad = {
  sessionId: string
  limit: number
  window?: SelectedTimelineWindow
  result: QueryResultLike
}

// edge timelines are owner-backed. the stream signals durable changes after the
// snapshot cursor, so an open conversation needs no reads while it is quiet.
export function startEdgeTimeline({
  sessionId,
  pageSize,
  conversationLimit,
  streamActive,
  onSessionFrame,
  setEdgeTimeline,
}: {
  sessionId: string
  pageSize: number
  conversationLimit: number
  streamActive: boolean
  onSessionFrame: (frame: ApiWsEvent) => void
  setEdgeTimeline: Dispatch<SetStateAction<EdgeTimelineLoad | undefined>>
}) {
  const controller = new AbortController()
  const { signal } = controller
  const path = `/api/sessions/${encodeURIComponent(sessionId)}/timeline`
  let live = streamActive
  let limit = conversationLimit
  let needsSnapshot = false
  let draft: Extract<ApiWsEvent, { type: 'activity.assistant_message' }> | undefined
  let pendingEnd: Extract<ApiWsEvent, { type: 'turn.end' }> | undefined
  let finalForDraft = false
  let ready = false
  let reading = false
  let dirty = false
  let cursor = 0
  let auxCursor: string | undefined
  let readTimer: ReturnType<typeof setTimeout> | undefined
  let stopStream: (() => void) | undefined
  let reportedFailure = false

  function reportFailure(phase: 'snapshot' | 'delta' | 'stream', error: unknown) {
    if (reportedFailure) return
    reportedFailure = true
    recordDiagnosticEvent('cloud.timeline.error', {
      sessionId,
      phase,
      message: error instanceof Error ? error.message : String(error),
    })
  }

  function finishTurn() {
    if (!pendingEnd) return
    onSessionFrame(pendingEnd)
    pendingEnd = undefined
    draft = undefined
    finalForDraft = false
  }

  function scheduleRead(snapshot: boolean, delay: number) {
    needsSnapshot ||= snapshot
    if (readTimer !== undefined) return
    readTimer = setTimeout(() => {
      readTimer = undefined
      void read(needsSnapshot)
    }, delay)
  }

  function requestDelta() {
    dirty = true
    if (!reading) scheduleRead(false, EDGE_TIMELINE_COALESCE_MS)
  }

  function watchConversation() {
    let stopped = false
    let socket: Awaited<ReturnType<typeof openActiveCloudConversationSocket>> | undefined
    let timer: ReturnType<typeof setTimeout> | undefined
    let retryDelay = EDGE_TIMELINE_RETRY_MS

    function retry(error?: unknown) {
      if (stopped) return
      if (error !== undefined) reportFailure('stream', error)
      timer = setTimeout(connect, retryDelay)
      retryDelay = Math.min(retryDelay * 2, 30_000)
    }

    async function connect() {
      let next: Awaited<ReturnType<typeof openActiveCloudConversationSocket>>
      try {
        next = await openActiveCloudConversationSocket(sessionId)
      } catch (error) {
        retry(error)
        return
      }
      if (stopped) {
        next.close()
        return
      }
      socket = next
      let openedAt = 0
      next.onopen = () => {
        next.send(JSON.stringify({ op: 'subscribe', session: sessionId, since_seq: cursor, summary_only: false }))
        openedAt = Date.now()
      }
      next.onmessage = ({ data }) => {
        if (stopped) return
        const frame: ApiWsEvent = JSON.parse(data)
        if (frame.type === 'thinking' && frame.session_id === sessionId) onSessionFrame(frame)
        if (frame.type === 'activity.assistant_message' || frame.type === 'turn.end') {
          if (frame.session_id !== sessionId) return
          if (frame.type === 'activity.assistant_message') {
            if (frame.is_streaming) {
              if (pendingEnd && pendingEnd.turn_id !== frame.turn_id) finishTurn()
              if (pendingEnd) return
              draft = frame.text ? frame : undefined
              finalForDraft = false
              onSessionFrame(frame)
              return
            }
            onSessionFrame(frame)
            if (draft && draft.turn_id === frame.turn_id) {
              finalForDraft = true
              finishTurn()
            }
          } else if (draft && draft.turn_id === frame.turn_id) {
            pendingEnd = frame
            if (finalForDraft) finishTurn()
          } else {
            onSessionFrame(frame)
          }
        }
        if (
          frame.type.startsWith('activity.') ||
          frame.type.startsWith('turn.') ||
          frame.type === 'event'
        ) requestDelta()
      }
      next.onerror = (error) => {
        if (!stopped) reportFailure('stream', error)
      }
      next.onclose = () => {
        socket = undefined
        if (openedAt && Date.now() - openedAt >= retryDelay) retryDelay = EDGE_TIMELINE_RETRY_MS
        retry()
      }
    }

    void connect()
    return () => {
      stopped = true
      clearTimeout(timer)
      socket?.close()
    }
  }

  const fetchTimeline = (since: number, limit: number, aux?: string) =>
    fetchActiveCloudSessionJSON<ApiTimeline>({
      sessionID: sessionId,
      path,
      query: `?since_seq=${since}&limit=${limit + 1}${aux ? `&aux_cursor=${encodeURIComponent(aux)}` : ''}`,
      signal,
    })

  async function read(snapshot: boolean) {
    const requestedLimit = limit
    reading = true
    needsSnapshot = false
    dirty = false
    try {
      let timeline = await fetchTimeline(snapshot ? 0 : cursor, snapshot ? requestedLimit : pageSize, snapshot ? undefined : auxCursor)
      if (signal.aborted) return
      // a trimmed delta can skip visible rows. replace that burst with a bounded snapshot.
      if (!snapshot && timeline.entries.filter((entry) => !isAuxiliaryTimelineEntry(entry)).length > pageSize) {
        snapshot = true
        timeline = await fetchTimeline(0, requestedLimit)
        if (signal.aborted) return
      }
      if (requestedLimit !== limit) return
      reportedFailure = false
      auxCursor = timeline.aux_cursor ?? undefined
      cursor = snapshot ? timeline.next_seq : Math.max(cursor, timeline.next_seq)
      ready = true
      setEdgeTimeline((current) => {
        const previous = current?.sessionId === sessionId ? current.window : undefined
        const window = snapshot
          ? applySelectedTimelineSnapshot({ current: previous, sessionId, limit: requestedLimit, timeline })
          : previous && applySelectedTimelineDelta({ current: previous, sessionId, limit: requestedLimit, timeline })
        if (window === previous && current?.result.type === 'complete') return current
        return { sessionId, limit: requestedLimit, window, result: { type: 'complete' } }
      })
      // turn.end shares the raw log sequence with the snapshot. keep the
      // last draft visible until a final frame or its durable boundary arrives.
      if (pendingEnd && cursor >= pendingEnd.seq) finishTurn()
      if (pendingEnd) scheduleRead(false, EDGE_TIMELINE_RETRY_MS)
      if (live) stopStream ??= watchConversation()
    } catch (error) {
      if (signal.aborted) return
      reportFailure(snapshot ? 'snapshot' : 'delta', error)
      if (!ready) {
        setEdgeTimeline((current) => ({
          sessionId,
          limit: requestedLimit,
          window: current?.sessionId === sessionId ? current.window : undefined,
          result: { type: 'error', error },
        }))
      }
      if (live) scheduleRead(snapshot, EDGE_TIMELINE_RETRY_MS)
    } finally {
      reading = false
      if (!signal.aborted && needsSnapshot) scheduleRead(true, 0)
      else if (!signal.aborted && ready && dirty) scheduleRead(false, EDGE_TIMELINE_COALESCE_MS)
    }
  }

  setEdgeTimeline((current) => ({
    sessionId,
    limit: conversationLimit,
    window: current?.sessionId === sessionId ? current.window : undefined,
    result: PENDING_EDGE_TIMELINE_RESULT,
  }))
  void read(true)

  return {
    setLimit(next: number) {
      if (next === limit) return
      limit = next
      needsSnapshot = true
      if (reading) return
      clearTimeout(readTimer)
      readTimer = undefined
      void read(true)
    },
    setLive(next: boolean) {
      if (live === next) return
      live = next
      if (live) {
        if (ready) stopStream = watchConversation()
        else if (!reading && readTimer === undefined) void read(true)
      } else {
        stopStream?.()
        stopStream = undefined
        clearTimeout(readTimer)
        readTimer = undefined
        // an exit can arrive in the roster before the final conversation event.
        if (ready) requestDelta()
      }
    },
    dispose() {
      controller.abort()
      if (draft) onSessionFrame({ ...draft, text: '' })
      clearTimeout(readTimer)
      stopStream?.()
    },
  }
}
