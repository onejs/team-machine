import { useCallback, useEffect, useMemo, useRef } from 'react'
import type { OverviewCard } from '../overviewModel'

// follow mode tours the visible chats, including turns still in progress.
// picking a chat yourself ends the tour: the reader chose where to look.
export const FOLLOW_DWELL_MS = 8_000

type FollowCard = Pick<OverviewCard, 'sessionId' | 'status' | 'lastAgentMessageTsMs'>

export function overviewFollowTarget(
  cards: readonly FollowCard[],
  currentId: string | undefined
): string | undefined {
  const candidates = cards.filter((card) =>
    card.status === 'working' || card.status === 'waiting' ||
    card.lastAgentMessageTsMs > 0
  )
  if (!candidates.length) return currentId
  const index = candidates.findIndex((card) => card.sessionId === currentId)
  return candidates[(index + 1) % candidates.length]?.sessionId
}

export function overviewFollowDelay(now: number, lastSwitchAt: number): number {
  return Math.max(0, lastSwitchAt + FOLLOW_DWELL_MS - now)
}

// the tour owns a selection only while it is the one it made itself.
export function overviewFollowInterrupted(selectedId: string | undefined, tourPickId: string | undefined): boolean {
  return selectedId !== tourPickId
}

export function useOverviewFollow({
  enabled,
  cards,
  selectedId,
  select,
  onInterrupt,
}: {
  enabled: boolean
  cards: readonly FollowCard[]
  selectedId: string | undefined
  select: (id: string) => void
  onInterrupt: () => void
}) {
  const lastSwitchAtRef = useRef(0)
  const tourPickRef = useRef<string | undefined>(undefined)
  const tourSelect = useCallback((id: string) => {
    tourPickRef.current = id
    select(id)
  }, [select])
  useEffect(() => {
    lastSwitchAtRef.current = Date.now()
    if (enabled && overviewFollowInterrupted(selectedId, tourPickRef.current)) onInterrupt()
    // only a selection change can interrupt; turning the tour on adopts the
    // current chat as its own.
  }, [selectedId])
  useEffect(() => {
    if (enabled) tourPickRef.current = selectedId
  }, [enabled])
  const target = useMemo(
    () => (enabled ? overviewFollowTarget(cards, selectedId) : undefined),
    [enabled, cards, selectedId]
  )
  // the timer restarts only when the target itself changes, so a burst of card
  // updates that keeps the same winner does not push the switch out.
  useEffect(() => {
    if (!target || target === selectedId) return
    const timer = setTimeout(() => tourSelect(target), overviewFollowDelay(Date.now(), lastSwitchAtRef.current))
    return () => clearTimeout(timer)
  }, [target, selectedId, tourSelect])
  return tourSelect
}
