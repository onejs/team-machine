type AutoPipShare = {
  id: string
  sessionId: string
  createdAtMs: number
}

export type AutoPipSeenState = {
  seenIds: Set<string>
  baselineAtMs: number
  newestCreatedAtMsBySession: Map<string, number>
} | null

// Bump when the on-disk shape changes. parseAutoPipSeen returns null on mismatch
// so a relaunch cannot treat an unreadable file as a first-run empty watermark
// (that path marks the whole catalog seen and drops a share created while down).
export const AUTO_PIP_SEEN_STATE_VERSION = 1

export type PersistedAutoPipSeen = {
  version: number
  baselineAtMs: number
  newestCreatedAtMsBySession: [string, number][]
  // questions this device already opened in the pip. optional so a file
  // written before asks were tracked by id still loads.
  presentedAskIds?: string[]
}

export function serializeAutoPipSeen(
  seen: NonNullable<AutoPipSeenState>,
  presentedAskIds: readonly string[]
): PersistedAutoPipSeen {
  return {
    version: AUTO_PIP_SEEN_STATE_VERSION,
    baselineAtMs: seen.baselineAtMs,
    newestCreatedAtMsBySession: [...seen.newestCreatedAtMsBySession.entries()],
    presentedAskIds: [...presentedAskIds],
  }
}

export function parsePresentedAskIds(raw: unknown): string[] {
  const ids = (raw as Partial<PersistedAutoPipSeen> | null)?.presentedAskIds
  if (!Array.isArray(ids)) return []
  return ids.filter((id): id is string => typeof id === 'string' && id.length > 0)
}

export function parseAutoPipSeen(raw: unknown): NonNullable<AutoPipSeenState> | null {
  if (!raw || typeof raw !== 'object') return null
  const parsed = raw as Partial<PersistedAutoPipSeen>
  if (parsed.version !== AUTO_PIP_SEEN_STATE_VERSION) return null
  if (typeof parsed.baselineAtMs !== 'number' || !Number.isFinite(parsed.baselineAtMs)) return null
  if (!Array.isArray(parsed.newestCreatedAtMsBySession)) return null
  const newestCreatedAtMsBySession = new Map<string, number>()
  for (const entry of parsed.newestCreatedAtMsBySession) {
    if (!Array.isArray(entry) || entry.length !== 2) continue
    const [sessionId, createdAtMs] = entry
    if (typeof sessionId !== 'string' || sessionId.length === 0) continue
    if (typeof createdAtMs !== 'number' || !Number.isFinite(createdAtMs)) continue
    newestCreatedAtMsBySession.set(
      sessionId,
      Math.max(newestCreatedAtMsBySession.get(sessionId) ?? 0, createdAtMs)
    )
  }
  return {
    // seenIds are in-memory only. a relaunch rebuilds them from delivered rows
    // against these watermarks so a share created while the device was down
    // still opens, and older catalog rows do not.
    seenIds: new Set(),
    baselineAtMs: parsed.baselineAtMs,
    newestCreatedAtMsBySession,
  }
}

export function autoPipSeenWatermarkKey(seen: AutoPipSeenState): string {
  if (!seen) return ''
  const sessions = [...seen.newestCreatedAtMsBySession.entries()].sort(([left], [right]) =>
    left < right ? -1 : left > right ? 1 : 0
  )
  return `${seen.baselineAtMs}:${sessions.map(([id, ms]) => `${id}=${ms}`).join(',')}`
}

// The presented set is a QUEUE, not a single slot.
//
// Every share nextAutoPipShares reports as new goes in here, in arrival order, and
// the bridge opens them one beat apart. The ids are also marked seen when the
// queue is handed over, so the catalog cannot re-report them: the queue is what
// keeps a share that arrived behind another share (or behind the composer's
// suppression) from being marked seen and silently dropped, which the owner
// reports as "the share never came to me".
export function enqueueAutoPipShares<Item extends { id: string }>(
  pending: readonly Item[],
  incoming: readonly Item[]
): Item[] {
  const queued = new Set(pending.map((item) => item.id))
  const next = pending.slice()
  for (const item of incoming) {
    if (queued.has(item.id)) continue
    queued.add(item.id)
    next.push(item)
  }
  return next
}


// a question opens the preview once per device, keyed by the question id.
export type AutoPipAsk = { id: string; createdAtMs: number }

export const AUTO_PIP_PRESENTED_ASK_LIMIT = 500

export function freshAutoPipAsks(
  asks: readonly AutoPipAsk[],
  presented: ReadonlySet<string>,
  nowMs: number
): string[] {
  return asks
    .filter((ask) => !presented.has(ask.id) && ask.createdAtMs > nowMs - AUTO_PIP_MAX_SHARE_AGE_MS)
    .map((ask) => ask.id)
}

export function rememberPresentedAsks(presented: readonly string[], ids: readonly string[]): string[] {
  const next = presented.filter((id) => !ids.includes(id))
  next.push(...ids)
  return next.slice(Math.max(0, next.length - AUTO_PIP_PRESENTED_ASK_LIMIT))
}

// day-old rows stay in inbox history. recent arrivals all enter the deck in
// one update, so a reconnect must not mark an unpresented share seen.
export const AUTO_PIP_MAX_SHARE_AGE_MS = 24 * 60 * 60 * 1000

export function nextAutoPipShares(
  seen: AutoPipSeenState,
  shares: readonly AutoPipShare[],
  queryComplete: boolean,
  baselineAtMs: number
): { seen: AutoPipSeenState; openIds: string[] } {
  if (!queryComplete) return { seen, openIds: [] }
  // baselineAtMs doubles as now: the caller passes Date.now(). It seeds the
  // first-run baseline and ages backlog rows here.
  const nowMs = baselineAtMs
  if (!seen) {
    const seenIds = new Set<string>()
    const newestCreatedAtMsBySession = new Map<string, number>()
    for (const share of shares) {
      seenIds.add(share.id)
      newestCreatedAtMsBySession.set(
        share.sessionId,
        Math.max(newestCreatedAtMsBySession.get(share.sessionId) ?? 0, share.createdAtMs)
      )
    }
    return {
      seen: { seenIds, baselineAtMs, newestCreatedAtMsBySession },
      openIds: [],
    }
  }

  const seenIds = new Set(seen.seenIds)
  const newestCreatedAtMsBySession = new Map(seen.newestCreatedAtMsBySession)
  const freshIds: string[] = []
  for (const share of shares) {
    if (seenIds.has(share.id)) continue
    seenIds.add(share.id)

    // a newly synced row can be older than shares already seen in its session.
    // compare creation watermarks so old rows become seen without opening.
    const sessionWatermark = seen.newestCreatedAtMsBySession.get(share.sessionId)
    if (share.createdAtMs > (sessionWatermark ?? seen.baselineAtMs)) {
      // ancient rows become seen without opening even when the watermark is
      // older than they are: a day-old share is inbox history, not a PiP.
      if (share.createdAtMs > nowMs - AUTO_PIP_MAX_SHARE_AGE_MS) {
        freshIds.push(share.id)
      }
    }

    newestCreatedAtMsBySession.set(
      share.sessionId,
      Math.max(newestCreatedAtMsBySession.get(share.sessionId) ?? 0, share.createdAtMs)
    )
  }
  return {
    seen: { seenIds, baselineAtMs: seen.baselineAtMs, newestCreatedAtMsBySession },
    openIds: freshIds,
  }
}
