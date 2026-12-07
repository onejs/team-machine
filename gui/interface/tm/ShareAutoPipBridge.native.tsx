import { One } from 'one'
import { memo, useCallback, useEffect, useRef, useState } from 'react'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { useFloatingPip } from './FloatingPip'
import {
  autoPipSeenWatermarkKey,
  enqueueAutoPipShares,
  freshAutoPipAsks,
  nextAutoPipShares,
  rememberPresentedAsks,
  type AutoPipSeenState,
} from './shareAutoPipModel'
import { loadAutoPipSeen, saveAutoPipSeen } from './shareAutoPipSeenPersistence'
import { useSharedMobileComposerEngagement } from './SharedMobileComposer'
import {
  AUTO_SHARE_SETTLE_MS,
  AUTO_SHARE_PRESENTATION,
  shouldHoldAutoPipForComposer,
  shouldRecordAutoShareSuppressed,
} from './sharePresentationModel'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import { useLatestRef } from './useStableCallback'
import { useFeedState } from '~/features/tm/feed/useFeed'
import type { FeedEntry } from '~/features/tm/feed/model'
import { consumePendingItemAlertHaptic } from '~/interface/platform/alertDelivery.native'
import { useScreenCaptured } from '~/interface/platform/screenCaptured.native'

type AutoPipArrival = { id: string; entry: FeedEntry; askId?: string }

// keep the existing watermarks across the switch to a single deck.
function autoPipCandidate(entry: FeedEntry) {
  const share = entry.share
  return {
    id: share?.id ?? `update:${entry.inboxIds[0]}`,
    sessionId: share ? entry.sessionId || entry.key : `update:${entry.legacyAgentKey ?? entry.sessionId}`,
    createdAtMs: share?.createdAtMs ?? entry.timestamp,
  }
}

type SeenHydration = 'pending' | 'ready' | 'disabled'

export const ShareAutoPipBridge = memo(function ShareAutoPipBridge() {
  const connection = useTeamMachineConnectionValue()
  const { entries, loaded } = useFeedState()
  const pip = useFloatingPip()
  const composerEngagement = useSharedMobileComposerEngagement()
  const captured = useScreenCaptured()
  const seenRef = useRef<AutoPipSeenState>(null)
  const persistEnabledRef = useRef(false)
  const lastPersistedKeyRef = useRef('')
  const presentedAsksRef = useRef<string[]>([])
  const lastSuppressedKeyRef = useRef<string | null>(null)
  const [seenHydration, setSeenHydration] = useState<SeenHydration>('pending')
  // Shares that are new (the seen watermark has not covered them yet) and have not
  // been opened yet, oldest first. Nothing opens a card except the drain below, so
  // a share waits its turn instead of being dropped when another share is newer.
  const pendingRef = useRef<AutoPipArrival[]>([])
  const drainTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  // The drain timer fires outside React's render, so it reads the live PiP and
  // composer engagement through refs rather than through a captured render's values.
  const pipRef = useLatestRef(pip)
  const engagementRef = useLatestRef(composerEngagement)
  const capturedRef = useLatestRef(captured)

  useEffect(() => {
    let cancelled = false
    void loadAutoPipSeen().then((result) => {
      if (cancelled) return
      if (result.status === 'failed') {
        setSeenHydration('disabled')
        return
      }
      if (result.status === 'loaded') {
        seenRef.current = result.seen
        presentedAsksRef.current = result.presentedAskIds
        lastPersistedKeyRef.current = persistKey(result.seen, result.presentedAskIds)
      }
      persistEnabledRef.current = true
      setSeenHydration('ready')
    })
    return () => {
      cancelled = true
    }
  }, [])

  const persistSeen = useCallback(() => {
    const seen = seenRef.current
    if (!persistEnabledRef.current || !seen) return
    const key = persistKey(seen, presentedAsksRef.current)
    if (key === lastPersistedKeyRef.current) return
    lastPersistedKeyRef.current = key
    void saveAutoPipSeen(seen, presentedAsksRef.current)
  }, [])

  // deal the queue behind the presented card in one update, with waiting
  // questions first, then newest first.
  const presentQueue = useCallback(() => {
    const queued = pendingRef.current
    if (queued.length === 0) return
    pendingRef.current = []
    const engagement = engagementRef.current
    const newestFirst = [...queued].sort(
      (a, b) => Number(!!b.askId) - Number(!!a.askId) || b.entry.createdAt - a.entry.createdAt
    )
    recordDiagnosticEvent('share.auto_present', {
      presentation: AUTO_SHARE_PRESENTATION,
      shares: newestFirst.length,
      asks: newestFirst.filter((arrival) => !!arrival.askId).length,
      composerSessionId: engagement.sessionId,
      hasDraft: engagement.hasDraft,
      hasContent: engagement.hasContent,
      voiceActive: engagement.voiceActive,
      engaged: engagement.engaged,
    })
    pipRef.current.openFeed(newestFirst.map(({ entry }) => entry), { presentation: AUTO_SHARE_PRESENTATION })
    const dealtAlertIds = queued.flatMap(({ entry }) => entry.share ? [...entry.inboxIds, entry.share.id] : entry.inboxIds)
    if (consumePendingItemAlertHaptic(dealtAlertIds)) {
      void One.Haptics.impact('soft')
    }
    const askIds = queued.flatMap(({ askId }) => askId ? [askId] : [])
    if (askIds.length > 0) {
      presentedAsksRef.current = rememberPresentedAsks(presentedAsksRef.current, askIds)
      persistSeen()
    }
  }, [engagementRef, pipRef, persistSeen])

  const drainAutoShares = useCallback(
    (delayMs: number) => {
      if (drainTimerRef.current !== null) return
      if (pendingRef.current.length === 0) return
      drainTimerRef.current = setTimeout(() => {
        drainTimerRef.current = null
        // the user started composing while the queue was settling: hold the
        // queue and let the effect below resume when that draft, attachment,
        // or dictation ends — unless an ask is waiting, which never waits.
        if (capturedRef.current || shouldHoldAutoPipForComposer(engagementRef.current, pendingRef.current.some((arrival) => !!arrival.askId))) {
          return
        }
        presentQueue()
      }, delayMs)
    },
    [capturedRef, engagementRef, presentQueue]
  )

  useEffect(
    () => () => {
      if (drainTimerRef.current !== null) clearTimeout(drainTimerRef.current)
      drainTimerRef.current = null
    },
    []
  )

  useEffect(() => {
    if (seenHydration !== 'ready') return
    if (connection.status !== 'live' && connection.status !== 'fixture') return
    if (!loaded) return
    const now = Date.now()
    const candidates = entries.filter((entry) => !entry.question && entry.autoOpen && (entry.share ? !!entry.sessionId : entry.unread))
    const next = nextAutoPipShares(seenRef.current, candidates.map(autoPipCandidate).sort((a, b) => a.createdAtMs - b.createdAtMs), true, now)
    const openIds = new Set(next.openIds)
    const freshAskIds = new Set(freshAutoPipAsks(
      entries.flatMap((entry) => entry.question && entry.needsReply && entry.unread
        ? [{ id: entry.question.item_id, createdAtMs: entry.question.created_at_ms }]
        : []),
      new Set(presentedAsksRef.current),
      now,
    ))
    const incoming = entries.flatMap((entry): AutoPipArrival[] => {
      if (entry.question) return freshAskIds.has(entry.question.item_id)
        ? [{ id: entry.key, entry, askId: entry.question.item_id }]
        : []
      return entry.unread && openIds.has(autoPipCandidate(entry).id) ? [{ id: entry.key, entry }] : []
    })
    pendingRef.current = enqueueAutoPipShares(pendingRef.current, incoming)
    const commitSeen = () => {
      seenRef.current = next.seen
      persistSeen()
    }
    if (pendingRef.current.length === 0) {
      // nothing to open. The seen watermark still advances for older rows that
      // arrive after the session's newer shares (see nextAutoPipShares).
      commitSeen()
      lastSuppressedKeyRef.current = null
      return
    }
    // a recorded or mirrored screen holds the queue too, asks included, and deals it when capture ends.
    if (captured) return
    // Preserve the composer contract: a share waits while the user holds a draft,
    // attachment, or dictation. An empty focused input does not latch. Do not
    // commit the new ids yet, so this effect presents them once that work ends.
    // An ask never waits: a blocked agent opens the pip even mid-composition.
    if (shouldHoldAutoPipForComposer(composerEngagement, pendingRef.current.some((arrival) => !!arrival.askId))) {
      const decision = shouldRecordAutoShareSuppressed(lastSuppressedKeyRef.current, next.openIds)
      lastSuppressedKeyRef.current = decision.key
      if (decision.record) {
        recordDiagnosticEvent('share.auto_suppressed', {
          deferred: next.openIds.length,
          composerSessionId: composerEngagement.sessionId,
          hasDraft: composerEngagement.hasDraft,
          hasContent: composerEngagement.hasContent,
          voiceActive: composerEngagement.voiceActive,
          engaged: composerEngagement.engaged,
        })
      }
      return
    }
    lastSuppressedKeyRef.current = null
    commitSeen()
    drainAutoShares(AUTO_SHARE_SETTLE_MS)
  }, [
    captured,
    composerEngagement,
    connection,
    drainAutoShares,
    entries,
    loaded,
    persistSeen,
    pip,
    seenHydration,
  ])

  return null
})

function persistKey(seen: AutoPipSeenState, presentedAskIds: readonly string[]): string {
  return `${autoPipSeenWatermarkKey(seen)}|${presentedAskIds.join(',')}`
}
