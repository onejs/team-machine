import type { OverviewCard } from '../../overviewModel'

const MAX_BADGE_COUNT = 99

// past 99 a count stops telling you anything, so the badge goes away.
export function formatTabBadge(count: number): string | undefined {
  if (!Number.isFinite(count) || count <= 0 || count > MAX_BADGE_COUNT) return undefined
  return String(Math.floor(count))
}

export function countRunningSessions(cards: readonly OverviewCard[]): number {
  let count = 0
  for (const card of cards) {
    if (card.status === 'working') count += 1
  }
  return count
}
