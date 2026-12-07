const FRESH_SESSION_STREAM_WINDOW_MS = 90_000

export function conversationSubscriptionSinceSeq({
  replayCursor,
  timelineNextSeq,
  hasTimeline,
  startedAtMs,
  now = Date.now(),
}: {
  replayCursor?: number
  timelineNextSeq: number
  hasTimeline: boolean
  startedAtMs?: number | null
  now?: number
}): number | undefined {
  if (replayCursor !== undefined) return Math.max(replayCursor, timelineNextSeq)
  if (hasTimeline) return undefined
  if (!startedAtMs || !Number.isFinite(startedAtMs)) return undefined
  return now - startedAtMs <= FRESH_SESSION_STREAM_WINDOW_MS ? timelineNextSeq : undefined
}
