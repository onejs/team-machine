import { resolvedPendingSessionId } from '~/features/tm/pendingSessionLaunch'
import { useHeldValue } from './mobile/useStableMenuActions'
import { commitOverviewOrder, holdOverviewOrder, type OverviewCard } from './overviewModel'

// Holding slot order is an identity-preserving algorithm, not redundant render
// memoization: cards must not jump when daemon activity re-sorts the input.
export function useHeldOverviewCards(
  cards: OverviewCard[],
  orderResetKey?: string | number,
): OverviewCard[] {
  return useHeldValue<{ resetKey: string | number | undefined; order: string[]; merged: OverviewCard[] }>(
    (previous) => {
      const order = previous && previous.resetKey === orderResetKey ? previous.order : []
      const merged = holdOverviewOrder(cards, order, resolvedPendingSessionId)
      const nextOrder = commitOverviewOrder(merged, order, resolvedPendingSessionId)
      return { resetKey: orderResetKey, order: nextOrder, merged }
    },
    [cards, orderResetKey],
  ).merged
}
