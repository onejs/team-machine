import type { ActivityStatus } from '~/features/tm/types'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { sessionStatus } from '~/features/tm/sessionView'
import { sessionDisplayTitle } from './workspaceModel'

export const STATUS_LABEL = {
  working: 'working',
  review: 'in review',
  waiting: 'waiting',
  idle: 'idle',
  done: 'done',
} as const satisfies Record<ActivityStatus, string>

export const STATUS_RANK: Record<ActivityStatus, number> = {
  waiting: 0,
  working: 1,
  review: 2,
  idle: 3,
  done: 4,
}

// step 11 is the scale's contrast-guaranteed text step on pale rows in both themes;
// idle stays on the neutral it already used.
const STATUS_TEXT_TOKEN = {
  working: 'green11',
  review: 'accent11',
  waiting: 'yellow11',
  done: 'blue11',
  idle: 'color9',
} as const satisfies Record<ActivityStatus, string>

export function statusTextToken(s: ActivityStatus) {
  return STATUS_TEXT_TOKEN[s]
}

// surface the ones that want a human first, then active, then the rest.
export function compareSessions(a: SessionRow, b: SessionRow) {
  const awaiting = Number(!!b.awaiting_answer) - Number(!!a.awaiting_answer)
  if (awaiting) return awaiting
  return (
    STATUS_RANK[sessionStatus(a)] - STATUS_RANK[sessionStatus(b)] ||
    sessionDisplayTitle(a).localeCompare(sessionDisplayTitle(b))
  )
}
