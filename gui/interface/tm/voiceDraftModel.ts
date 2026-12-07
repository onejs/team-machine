// Render a voice transcript onto the draft that was present when dictation
// started (the `base`). Interim results stream in live as `base + transcript`,
// so a growing transcript REPLACES the previous interim (the base is fixed)
// rather than accumulating — this is the real-time-while-you-talk display.
//
// Note: text typed while actively dictating is overwritten by the stream. That
// is the intended, restored pre-redesign behavior (editing mid-dictation is
// rare and live streaming is what the user wants back); the earlier redesign
// traded this away for edit-preservation and silently dropped the live display.
export function appendVoiceTranscript(base: string, transcript: string) {
  const voiceText = transcript.trim()
  if (!voiceText) return base
  const typedText = base.trimEnd()
  return typedText ? `${typedText} ${voiceText}` : voiceText
}

// remove only the draft produced by one completed recording. the common case
// is an exact match, which restores the byte-for-byte recording-start base.
// if text was appended after recording stopped, preserve that suffix. any
// other edit is left untouched rather than guessing and deleting typed text.
export function removeVoiceTranscript(
  currentDraft: string,
  baseDraft: string,
  completedVoiceDraft: string
) {
  if (!completedVoiceDraft || completedVoiceDraft === baseDraft) return currentDraft
  if (currentDraft === completedVoiceDraft) return baseDraft
  if (currentDraft.startsWith(completedVoiceDraft)) {
    return `${baseDraft}${currentDraft.slice(completedVoiceDraft.length)}`
  }
  return currentDraft
}

const WORD_TOKEN_RE = /[^\s,.;:!?…—–-]+/g

// STT engines emit cumulative transcripts for the whole recording run. When the
// user taps an agent row mid-recording to insert its session id into the draft,
// the words spoken up to that tap are baked into `base` and recorded as
// `consumedTranscript`. Subsequent cumulative transcripts slice after the
// consumed word count so new speech appears after the inserted agent id while
// punctuation/casing refinements on already-consumed words do not duplicate them.
export function sliceTranscriptAfterCheckpoint(transcript: string, checkpoint: string): string {
  const trimmedTranscript = transcript.trim()
  const trimmedCheckpoint = checkpoint.trim()
  if (!trimmedTranscript) return ''
  if (!trimmedCheckpoint) return trimmedTranscript
  const checkpointTokens = Array.from(trimmedCheckpoint.matchAll(WORD_TOKEN_RE))
  if (checkpointTokens.length === 0) return trimmedTranscript
  const transcriptTokens = Array.from(trimmedTranscript.matchAll(WORD_TOKEN_RE))
  if (transcriptTokens.length <= checkpointTokens.length) return ''
  const firstUnconsumedToken = transcriptTokens[checkpointTokens.length]
  if (!firstUnconsumedToken || firstUnconsumedToken.index == null) return ''
  return trimmedTranscript.slice(firstUnconsumedToken.index).trim()
}

export type VoiceCaptureTapUndo = {
  referencedSessionId: string
  previousBase: string
  previousConsumedTranscript: string
  previousDraft: string
  draftAfterInsert: string
}

export type VoiceCapturePreTapSnapshot = {
  base: string
  consumedTranscript: string
  draft: string
  lastTapUndo: VoiceCaptureTapUndo | null
}

export type VoiceCaptureSession = {
  sessionId: string
  initialBase: string
  base: string
  latestTranscript: string
  consumedTranscript: string
  lastTapUndo: VoiceCaptureTapUndo | null
  beforeLastTap: VoiceCapturePreTapSnapshot | null
}

export function createVoiceCaptureSession(
  sessionId: string,
  initialBase: string
): VoiceCaptureSession {
  return {
    sessionId,
    initialBase,
    base: initialBase,
    latestTranscript: '',
    consumedTranscript: '',
    lastTapUndo: null,
    beforeLastTap: null,
  }
}

export function applyVoiceCaptureTranscript(
  session: VoiceCaptureSession,
  transcript: string
): string {
  session.latestTranscript = transcript
  const unconsumed = sliceTranscriptAfterCheckpoint(transcript, session.consumedTranscript)
  if (unconsumed) {
    session.lastTapUndo = null
    session.beforeLastTap = null
  }
  return appendVoiceTranscript(session.base, unconsumed)
}

export function formatVoiceAgentReference(sessionId: string): string {
  return `[ID: ${sessionId.trim()}]`
}

export function applyVoiceCaptureAgentTap(
  session: VoiceCaptureSession,
  currentDraft: string,
  referencedSessionId: string
): { draft: string; action: 'inserted' | 'undone' } {
  const trimmedId = referencedSessionId.trim()
  if (!trimmedId) {
    return { draft: currentDraft, action: 'inserted' }
  }
  session.beforeLastTap = {
    base: session.base,
    consumedTranscript: session.consumedTranscript,
    draft: currentDraft,
    lastTapUndo: session.lastTapUndo ? { ...session.lastTapUndo } : null,
  }
  if (session.lastTapUndo && currentDraft === session.lastTapUndo.draftAfterInsert) {
    const undo = session.lastTapUndo
    session.base = undo.previousBase
    session.consumedTranscript = undo.previousConsumedTranscript
    session.lastTapUndo = null
    return { draft: undo.previousDraft, action: 'undone' }
  }
  const previousBase = session.base
  const previousConsumedTranscript = session.consumedTranscript
  const unconsumed = sliceTranscriptAfterCheckpoint(
    session.latestTranscript,
    session.consumedTranscript
  )
  const liveDraft = unconsumed ? appendVoiceTranscript(session.base, unconsumed) : currentDraft
  const nextDraft = appendVoiceTranscript(liveDraft, formatVoiceAgentReference(trimmedId))
  session.base = nextDraft
  session.consumedTranscript = session.latestTranscript
  session.lastTapUndo = {
    referencedSessionId: trimmedId,
    previousBase,
    previousConsumedTranscript,
    previousDraft: liveDraft,
    draftAfterInsert: nextDraft,
  }
  return { draft: nextDraft, action: 'inserted' }
}

export function revertVoiceCaptureDoubleTap(session: VoiceCaptureSession): string | null {
  const snapshot = session.beforeLastTap
  if (!snapshot) return null
  session.base = snapshot.base
  session.consumedTranscript = snapshot.consumedTranscript
  session.lastTapUndo = snapshot.lastTapUndo
  session.beforeLastTap = null
  return snapshot.draft
}

export function applyVoiceCaptureManualEdit(
  session: VoiceCaptureSession,
  draft: string
): void {
  session.base = draft
  session.consumedTranscript = session.latestTranscript
  session.lastTapUndo = null
  session.beforeLastTap = null
}

