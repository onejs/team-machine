import { useEffect, useMemo, useRef, type Dispatch, type SetStateAction } from 'react'
import type { TeamMachineViewModel } from '../tm/types'
import type { ApiTimelineEntry } from '../tm/api'
import { normalizeSelectedSessionId } from '../tm/storeRuntime'
import { useZeroReadState } from '../tm/zero/zeroReadState'
import { stablePayload } from '../tm/storeModel'
import {
  dropSupersededRunningToolActivity,
  liveOverlayActivityForTimeline,
  mergeActivity,
  mergeSelectedMessageTimelineWindow,
  timelineToActivity,
} from './timelineModel'
import { shouldPublishSelectedTimeline } from './selectedMessageWindowModel'

type QueryResultLike = { type?: string } | undefined

export function useSelectedMessageTimelineBridge({
  fixtureOnly,
  selectedSessionId,
  selectedTimelineEntries,
  selectedTimelineResult,
  snapshotNextSeq,
  setModel,
  requireInitialWindow = false,
}: {
  fixtureOnly: boolean
  selectedSessionId?: string
  selectedTimelineEntries: readonly ApiTimelineEntry[]
  selectedTimelineResult: QueryResultLike
  snapshotNextSeq: number
  setModel: Dispatch<SetStateAction<TeamMachineViewModel>>
  requireInitialWindow?: boolean
}) {
  const sessionId = normalizeSelectedSessionId(selectedSessionId)
  const queryComplete = selectedTimelineResult?.type === 'complete'
  const queryFailed = selectedTimelineResult?.type === 'error'
  const queryRead = useZeroReadState({
    complete: queryComplete,
    // ordinary reads can show local rows before grace elapses.
    hasRows: false,
    awaiting: !fixtureOnly && !!sessionId,
    readKey: sessionId,
  })
  const firstWindowReady =
    fixtureOnly ||
    !requireInitialWindow ||
    !sessionId ||
    shouldPublishSelectedTimeline({
      queryComplete,
      localRowCount: selectedTimelineEntries.length,
      stalled: queryRead === 'stalled' || queryFailed,
    })
  const publishedSessionRef = useRef<string | undefined>(undefined)
  // derive activity during render so the first commit after a chat switch paints
  // preloaded Zero rows immediately instead of waiting for setModel.
  const precomputedActivity = useMemo(
    () =>
      !fixtureOnly && sessionId && selectedTimelineEntries.length > 0
        ? timelineToActivity(selectedTimelineEntries, sessionId)
        : undefined,
    [fixtureOnly, selectedTimelineEntries, sessionId],
  )

  // persist the timeline and its replay cursor passively so switching chats
  // never schedules an urgent layout-effect commit over the navigation transition.
  useEffect(() => {
    if (fixtureOnly || !sessionId) {
      publishedSessionRef.current = undefined
      return
    }
    const alreadyPublished = publishedSessionRef.current === sessionId
    const stalled = queryRead === 'stalled' || (!alreadyPublished && queryFailed)
    if (!shouldPublishSelectedTimeline({
      queryComplete,
      localRowCount: selectedTimelineEntries.length,
      stalled,
    })) return
    const replaceWindow = queryComplete || (!alreadyPublished && selectedTimelineEntries.length > 0)
    publishedSessionRef.current = sessionId
    setModel((previous) => {
      const currentActivity = previous.activityBySession[sessionId] ?? []
      const currentEntries = previous.timelineBySession[sessionId] ?? []
      const timeline = stablePayload(currentEntries, mergeSelectedMessageTimelineWindow({
        current: currentEntries,
        zeroEntries: selectedTimelineEntries,
        zeroComplete: replaceWindow,
      }))
      const nextSeq = Math.max(
        previous.timelineNextSeqBySession[sessionId] ?? 0,
        snapshotNextSeq,
        timeline.at(-1)?.seq ?? 0,
      )
      let activity = currentActivity
      if (replaceWindow || timeline !== currentEntries) {
        // the merge can copy the window while keeping every entry in order.
        const timelineActivity =
          precomputedActivity && timeline.length === selectedTimelineEntries.length &&
          timeline.every((entry, index) => entry === selectedTimelineEntries[index])
            ? precomputedActivity
            : timelineToActivity(timeline, sessionId)
        // an incomplete window adds to the disk snapshot only as durable
        // entries arrive, so replaying the window can't consume tools twice.
        const mergedActivity = replaceWindow
          ? mergeActivity(timelineActivity, liveOverlayActivityForTimeline(currentActivity, timeline))
          : dropSupersededRunningToolActivity(mergeActivity(currentActivity, timelineActivity))
        activity = stablePayload(currentActivity, mergedActivity)
      }
      const nextLoaded =
        previous.zeroConversationLoadedBySession[sessionId] === true ||
        queryComplete ||
        stalled
      if (
        activity === currentActivity &&
        timeline === currentEntries &&
        previous.timelineNextSeqBySession[sessionId] === nextSeq &&
        previous.conversationReplayCursorBySession[sessionId] === nextSeq &&
        previous.zeroConversationLoadedBySession[sessionId] === nextLoaded
      ) {
        return previous
      }
      return {
        ...previous,
        timelineBySession: {
          ...previous.timelineBySession,
          [sessionId]: timeline,
        },
        timelineNextSeqBySession: {
          ...previous.timelineNextSeqBySession,
          [sessionId]: nextSeq,
        },
        conversationReplayCursorBySession: {
          ...previous.conversationReplayCursorBySession,
          [sessionId]: nextSeq,
        },
        activityBySession: {
          ...previous.activityBySession,
          [sessionId]: activity,
        },
        zeroConversationLoadedBySession:
          previous.zeroConversationLoadedBySession[sessionId] === nextLoaded
            ? previous.zeroConversationLoadedBySession
            : {
                ...previous.zeroConversationLoadedBySession,
                [sessionId]: nextLoaded,
              },
      }
    })
  }, [
    fixtureOnly,
    precomputedActivity,
    selectedTimelineEntries,
    queryComplete,
    queryFailed,
    queryRead,
    sessionId,
    setModel,
    snapshotNextSeq,
  ])
  return {
    initialWindowReady: firstWindowReady,
    immediateActivity: precomputedActivity,
    immediateLoaded: queryComplete || queryRead === 'stalled',
  }
}
