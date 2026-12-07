import type { TeamMachineViewModel } from './types'
import type { SessionRow } from './zeroSchema'

// bump when the snapshot shape changes incompatibly — a mismatched cache is dropped.
export const SESSION_CACHE_VERSION = 3

// bounds keep the snapshot small enough to write and parse cheaply on the embedded JS heap.
// in practice only sessions the user actually opened this run carry activity, so
// the real snapshot is far under these ceilings — they are a safety cap.
export const MAX_CACHED_SESSIONS = 12
export const MAX_CACHED_ACTIVITY = 30
export const MAX_CACHED_MESSAGES = 15

export type SessionCacheSnapshot = {
  version: number
  savedAtMs: number
  recentSessionIds?: string[]
  activityBySession: TeamMachineViewModel['activityBySession']
  messagesBySession: TeamMachineViewModel['messagesBySession']
}

function sessionRecency(session: Pick<SessionRow, 'last_state_change_ms' | 'started_at_ms'>): number {
  return Number(session.last_state_change_ms || session.started_at_ms || 0)
}

export function buildSessionSnapshot(
  model: TeamMachineViewModel,
  sessionRows: readonly SessionRow[] | ReadonlyMap<string, SessionRow>,
  savedAtMs: number,
  recentlyViewed: readonly string[] = [],
): SessionCacheSnapshot {
  const visitRank = new Map(recentlyViewed.map((id, index) => [id, index]))
  const top = [...sessionRows.values()]
    .filter(({ id }) => model.activityBySession[id]?.length || model.messagesBySession[id]?.length)
    .sort((a, b) => (visitRank.get(a.id) ?? Infinity) - (visitRank.get(b.id) ?? Infinity) || sessionRecency(b) - sessionRecency(a))
    .slice(0, MAX_CACHED_SESSIONS)

  const activityBySession: TeamMachineViewModel['activityBySession'] = {}
  const messagesBySession: TeamMachineViewModel['messagesBySession'] = {}

  for (const session of top) {
    const activity = model.activityBySession[session.id]
    if (activity?.length) activityBySession[session.id] = activity.slice(-MAX_CACHED_ACTIVITY)
    const messages = model.messagesBySession[session.id]
    if (messages?.length) messagesBySession[session.id] = messages.slice(-MAX_CACHED_MESSAGES)
  }

  return {
    version: SESSION_CACHE_VERSION,
    savedAtMs,
    recentSessionIds: top.map(({ id }) => id),
    activityBySession,
    messagesBySession,
  }
}

// Seed cached detail inputs. Live maps always win (spread last) so a snapshot
// can never clobber freshly-loaded data; the caller guards on an empty session
// list before calling. A `sending` row never reached server acknowledgement and
// cannot keep its mutation observer across an app restart, so restore that as
// failed and actionable. A `queued` row was already accepted by the server and
// must keep waiting for the durable history row with its exact id.
export function applySessionSnapshot(
  model: TeamMachineViewModel,
  snapshot: SessionCacheSnapshot | null | undefined
): TeamMachineViewModel {
  if (!snapshot || snapshot.version !== SESSION_CACHE_VERSION) return model
  const activityBySession: TeamMachineViewModel['activityBySession'] = {}
  for (const [sessionId, activity] of Object.entries(snapshot.activityBySession)) {
    activityBySession[sessionId] = activity.filter((item) => !item.streaming).map((item) =>
      item.kind === 'user' &&
      item.seq == null &&
      item.id.startsWith('local:') &&
      item.status === 'sending'
        ? { ...item, status: 'failed', statusDetail: 'not sent before the app closed' }
        : item
    )
  }
  return {
    ...model,
    activityBySession: { ...activityBySession, ...model.activityBySession },
    messagesBySession: { ...snapshot.messagesBySession, ...model.messagesBySession },
  }
}

// Leading+trailing throttle decision for the persist effect: how long to wait
// before the next write. 0 = write now (a full window has elapsed since the last
// write); otherwise the remaining ms to schedule a single trailing write for.
// Pure + timestamp-based on purpose — the store effect keys its throttle on the
// last-write time, NOT a stored timer handle, so React StrictMode's dev
// double-invoke (mount → cleanup → mount) can't wedge it.
export function snapshotWriteDelay(lastWriteMs: number, nowMs: number, throttleMs: number): number {
  const since = nowMs - lastWriteMs
  return since >= throttleMs ? 0 : throttleMs - since
}

// Guard a value parsed from disk before trusting it as a snapshot.
export function isSessionCacheSnapshot(value: unknown): value is SessionCacheSnapshot {
  if (!value || typeof value !== 'object') return false
  const v = value as Record<string, unknown>
  return (
    v.version === SESSION_CACHE_VERSION &&
    (v.recentSessionIds === undefined || (Array.isArray(v.recentSessionIds) && v.recentSessionIds.every((id) => typeof id === 'string'))) &&
    typeof v.activityBySession === 'object' &&
    v.activityBySession !== null &&
    typeof v.messagesBySession === 'object' &&
    v.messagesBySession !== null
  )
}
