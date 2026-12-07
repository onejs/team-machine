// retain the last committed board when the current view has no rows.
import { useRef } from 'react'

import type { OverviewCard } from '../overviewModel'

const NO_CARDS: OverviewCard[] = []

// a board pauses its rebuilds while another screen covers it (built is null)
// and keeps showing the cards it last built.
export function useBoardCards(built: OverviewCard[] | null): OverviewCard[] {
  'use no memo'
  const last = useRef(NO_CARDS)
  if (built) last.current = built
  return last.current
}
