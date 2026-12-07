// the registry orders idle surfaces; capture belongs to the surface that
// actually started it, including while the native mic is still starting.
export type ComposerRecordingOwner = { surfaceId: string; sessionId: string }

export type RankableComposerSurface = {
  id: string
  active: boolean
  priority?: number
  order: number
  overlay?: boolean
  placed?: boolean
  // floating dictation requests an explicit target before capture starts.
  voiceActive?: boolean
  sessionId?: string
}

export function topSurface<T extends RankableComposerSurface>(
  surfaces: Record<string, T>,
  underOverlays: boolean,
  recordingOwner?: ComposerRecordingOwner | null,
): T | undefined {
  let active: T | undefined
  let recordingSurface: T | undefined
  for (const surface of Object.values(surfaces)) {
    if (!surface.active || (underOverlays && surface.overlay)) continue
    if (recordingOwner && surface.id === recordingOwner.surfaceId && surface.sessionId === recordingOwner.sessionId) {
      recordingSurface = surface
    }
    if (!active) {
      active = surface
      continue
    }
    const priorityDelta = (surface.priority ?? 0) - (active.priority ?? 0)
    if (priorityDelta > 0 || (priorityDelta === 0 && outranksOnTie(surface, active))) {
      active = surface
    }
  }
  // a new floating dictation for another session is an intentional retarget.
  // opening a card or mirroring the same session's recording state is not.
  const retargetRequested = active?.overlay && !active.placed && active.voiceActive &&
    active.sessionId !== recordingOwner?.sessionId
  return recordingSurface && !retargetRequested ? recordingSurface : active
}

// the reply can show the same live draft without becoming the capture owner.
// another session's card must never receive that draft or recording.
export function selectComposerSurface<T extends RankableComposerSurface>(
  surfaces: Record<string, T>,
  recordingOwner: ComposerRecordingOwner | null,
): { surface: T | undefined; voiceOwnerKey: string | undefined } {
  const owner = topSurface(surfaces, false, recordingOwner)
  let reply: T | undefined
  for (const surface of Object.values(surfaces)) {
    if (!surface.active || !surface.overlay || !surface.placed || surface.sessionId !== owner?.sessionId) continue
    const priorityDelta = (surface.priority ?? 0) - (reply?.priority ?? 0)
    if (!reply || priorityDelta > 0 || (priorityDelta === 0 && outranksOnTie(surface, reply))) reply = surface
  }
  return { surface: reply ?? owner, voiceOwnerKey: owner?.id }
}

function outranksOnTie(
  candidate: RankableComposerSurface,
  incumbent: RankableComposerSurface,
): boolean {
  const candidateRetargeted = !!candidate.overlay && !candidate.placed
  const incumbentRetargeted = !!incumbent.overlay && !incumbent.placed
  if (candidateRetargeted !== incumbentRetargeted) return candidateRetargeted
  return candidate.order > incumbent.order
}
