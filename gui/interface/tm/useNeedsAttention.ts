import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { markInboxRead } from '~/features/tm/inbox/inboxActions'
import { useInboxItems } from '~/features/tm/inbox/useInbox'
import { useMacStartupSettled } from '~/features/tm/macLaunchState'
import { nowMs } from '~/features/tm/now'
import { onSessionSend } from '~/features/tm/useTeamMachineActions'
import { observeMutation, zero } from '~/features/tm/zeroClient'
import { zeroClientAvailable } from '~/features/tm/zeroClientGate'
import type { InboxItemRow, SessionRow } from '~/features/tm/zeroSchema'
import { showFeedback } from '~/interface/platform/toastFeedback'
import type { MenuAction } from './menuActions'
import {
  attentionInboxBySession,
  attentionTriage,
  nextSnoozeWake,
  resolveHeldAttention,
  type AttentionEntry,
} from './needsAttention'
import type { OverviewCard } from './overviewModel'
import { useHeldValue } from './mobile/useStableMenuActions'
import { useStableCallback } from './useStableCallback'

// the Needs attention rows for a board. membership holds still while `holding`
// (the pointer is over the list), so reaching for a row never moves the rows
// under the person. opening a chat settles its row (settleAttention).
export function useNeedsAttention(
  cards: readonly OverviewCard[],
  selectedId: string | { get(): string } | undefined,
  holding: boolean | { current: boolean },
) {
  const { rows } = useInboxItems(useMacStartupSettled())
  const inbox = useMemo(() => attentionInboxBySession(rows), [rows])
  const [now, setNow] = useState(nowMs)
  const [releaseTick, setReleaseTick] = useState(0)
  const deferredRef = useRef(false)
  const wake = nextSnoozeWake(cards, now)
  useEffect(() => {
    if (wake === undefined) return
    const timer = setTimeout(() => setNow(nowMs()), Math.max(0, wake - nowMs()) + 50)
    return () => clearTimeout(timer)
  }, [wake])
  // a settle or snooze changes the cards, which re-reads the clock
  const time = useMemo(() => Math.max(now, nowMs()), [cards, now, rows, releaseTick])
  const isHolding = typeof holding === 'boolean' ? holding : holding.current

  const entries = useHeldValue<AttentionEntry[]>((previous = []) => {
    const activeSelectedId = typeof selectedId === 'object' ? (selectedId.get() || undefined) : selectedId
    const resolved = resolveHeldAttention(previous, cards, inbox, time, activeSelectedId, isHolding)
    deferredRef.current = resolved.deferred
    return resolved.entries
  }, [cards, isHolding, inbox, releaseTick, selectedId, time])

  const flushHeld = useCallback(() => {
    if (!deferredRef.current) return
    deferredRef.current = false
    setReleaseTick((t) => t + 1)
  }, [])

  const attentionIds = useMemo(() => new Set(entries.map((entry) => entry.card.sessionId)), [entries])
  const getMenuActions = useStableCallback(
    (session: SessionRow): readonly MenuAction[] | undefined =>
      attentionIds.has(session.id) ? attentionMenuActions(session, rows) : undefined,
  )
  return { entries, getMenuActions, flushHeld }
}

const HOUR_MS = 60 * 60_000

function tomorrowMorning(now: number) {
  const date = new Date(now)
  date.setDate(date.getDate() + 1)
  date.setHours(9, 0, 0, 0)
  return date.getTime()
}

function attentionMenuActions(session: SessionRow, inbox: readonly InboxItemRow[]): MenuAction[] {
  return [
    { id: 'attention-done', title: 'Done', icon: 'checkmark.circle', onSelect: () => triage(session, inbox) },
    {
      kind: 'submenu',
      id: 'attention-snooze',
      title: 'Snooze',
      icon: 'clock',
      items: [
        { id: 'snooze-hour', title: 'For 1 hour', onSelect: () => triage(session, inbox, nowMs() + HOUR_MS) },
        { id: 'snooze-tomorrow', title: 'Until Tomorrow', onSelect: () => triage(session, inbox, tomorrowMorning(nowMs())) },
      ],
    },
  ]
}

function unreadAlerts(sessionId: string, inbox: readonly InboxItemRow[]) {
  return inbox.filter((row) => row.session_id === sessionId && row.kind === 'alert' && row.read_at_ms == null).map((row) => row.item_id)
}

function setTriage(sessionId: string, settledAt: number, snoozeUntil: number) {
  if (!zeroClientAvailable()) return
  observeMutation(zero.mutate.session.setChatControls({ id: sessionId, attentionSettledMs: settledAt, attentionSnoozeUntilMs: snoozeUntil }))
}

// opening a chat answers its Needs attention row until something newer pulls it back
export function settleAttention(sessionId: string) {
  setTriage(sessionId, nowMs(), 0)
}

// a reply from anywhere (the chat, the PiP, an answer card) answers the ask
onSessionSend(settleAttention)

function triage(session: SessionRow, inbox: readonly InboxItemRow[], snoozeUntil?: number) {
  const previous = attentionTriage(session)
  // a settle answers the session's alerts everywhere; questions still wait for an answer
  const alerts = snoozeUntil === undefined ? unreadAlerts(session.id, inbox) : []
  setTriage(session.id, nowMs(), snoozeUntil ?? 0)
  markInboxRead(alerts)
  showFeedback(snoozeUntil === undefined ? 'Marked done' : 'Snoozed', {
    durationMs: 6000,
    action: {
      label: 'Undo',
      onPress: () => {
        setTriage(session.id, previous.settledAt ?? 0, previous.snoozeUntil ?? 0)
        markInboxRead(alerts, false)
      },
    },
  })
}
