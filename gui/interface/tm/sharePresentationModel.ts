import type { FloatingPipPresentation } from './FloatingPip'

export type ShareComposerEngagement = {
  hasDraft: boolean
  hasContent: boolean
  voiceActive: boolean
  engaged: boolean
}

// An auto-opened share always comes up as the small docked PiP — a glanceable
// card, never a full-screen takeover. The user taps it to expand. (The redesign
// briefly opened these 'expanded' at rest, which is full-screen: it covered the
// composer and floated small share content inside a full-bleed card.)
export const AUTO_SHARE_PRESENTATION: FloatingPipPresentation = 'minimized'

// Do not auto-open a share while the user is actually composing (draft, attachment,
// or dictation). `engaged` also includes a focused empty input and stays true for
// long stretches; that must not latch, or shares wait forever and
// share.auto_suppressed floods the device log.
export function shouldSuppressAutoShare(engagement: ShareComposerEngagement): boolean {
  return engagement.hasDraft || engagement.hasContent || engagement.voiceActive
}

// An ask (an agent's open question) is a blocked agent waiting on the user,
// not FYI content: it opens the pip even while the user is composing. Shares
// and plain updates keep waiting for the draft to end.
export function shouldHoldAutoPipForComposer(engagement: ShareComposerEngagement, hasAsk: boolean): boolean {
  if (hasAsk) return false
  return shouldSuppressAutoShare(engagement)
}

// The auto-pip effect re-runs on every composer/catalog tick. Record suppression
// once per deferred id set, not once per tick (18126 events vs a 160-event ring).
export function shouldRecordAutoShareSuppressed(
  lastKey: string | null,
  openIds: readonly string[]
): { record: boolean; key: string } {
  const key = openIds.join(',')
  return { record: lastKey !== key, key }
}

// how long the bridge lets a burst of arrivals settle before dealing them.
//
// Everything that arrived while the app was away lands in the deck in ONE update,
// newest in front. Opening them one at a time raced each card's own open
// animation (forty shares in thirteen milliseconds showed none of them), and the
// cure that replaced it, one card per 900ms beat, meant opening the app after a
// while and watching the deck fill for most of a minute. A single deal has no
// per-card animation to race. The settle only gathers what Zero syncs in the
// same moment into that one deal.
export const AUTO_SHARE_SETTLE_MS = 80
