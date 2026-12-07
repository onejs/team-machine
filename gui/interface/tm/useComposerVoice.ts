import { One } from 'one'
import { useCallback, useEffect, useMemo, useRef, type RefObject } from 'react'
import { useLatestRef, useStableCallback } from './useStableCallback'
import type { Attachment } from './composerModel'
import {
  registerMobileVoiceAgentTapHandlers,
  subscribeMobileVoiceSessionPromotion,
  useIsMobileVoiceRecording,
} from './mobileVoiceActivity'
import type { SttEngineId } from './sttTypes'
import { useVoiceTranscription } from './useVoiceTranscription'
import type { VoiceAudio, VoicePhase } from './voiceCaptureTypes'
import { getComposerDraft, stashComposerDraft, flushComposerDrafts } from './composerDrafts'
import { flushDraftLibrary } from './draftLibrary'
import {
  appendVoiceTranscript,
  applyVoiceCaptureAgentTap,
  applyVoiceCaptureManualEdit,
  applyVoiceCaptureTranscript,
  createVoiceCaptureSession,
  revertVoiceCaptureDoubleTap,
  type VoiceCaptureSession,
} from './voiceDraftModel'

async function whileVoiceStarting(starting: { current: boolean }, start: () => Promise<void>) {
  try {
    await start()
  } finally {
    starting.current = false
  }
}

export type { VoicePhase }

// ios's own long-press duration. a press is a hold when the native gesture's
// duration says so: a js timer raced the release event, so a tap that
// landed while the js thread was busy came back as a hold, and a hold
// release stops and sends.
const VOICE_HOLD_TO_TALK_MS = 500
const EMPTY_VOICE_REQUESTS: readonly MobileVoiceRequest[] = []

export type MobileVoiceRequest = {
  token: number
  sessionId: string
  action: 'focus' | 'start' | 'stop-submit' | 'stop-keep' | 'stop-cancel'
  ptt?: boolean
  restoreSelectedId?: string
  restoreFocusSessionId?: string
}

// the composer's dictation: press to talk, hold to send, and the transcript's
// place in the draft, over whichever recorder the platform has
export function useComposerVoice({
  sessionId,
  hasSendTarget,
  canOpenVoiceBase,
  refuseVoiceStart,
  sttEngine,
  customDictionary,
  draftRef,
  draftDictatedViaVoiceRef,
  attachmentsRef,
  sessionIdRef,
  inputRef,
  updateDraft,
  submitText,
  setControlError,
  voiceRequest,
  voiceRequests,
  onVoiceRequestComplete,
  voiceOwnerKey,
  conformanceTranscript,
  transcribe,
}: {
  sessionId: string
  hasSendTarget: boolean
  canOpenVoiceBase: boolean
  // says no (and why) before the mic opens; nothing heard would have anywhere to go
  refuseVoiceStart: () => boolean
  sttEngine: SttEngineId
  customDictionary: readonly string[]
  draftRef: RefObject<string>
  draftDictatedViaVoiceRef: RefObject<boolean>
  attachmentsRef: RefObject<Attachment[]>
  sessionIdRef: RefObject<string>
  inputRef: RefObject<{ focus(): void } | null>
  updateDraft: (text: string, dictatedViaVoice?: boolean) => void
  submitText: (text: string, attachments: Attachment[], clearComposer: boolean) => Promise<void>
  setControlError: (message: string) => void
  voiceRequest?: MobileVoiceRequest
  voiceRequests?: readonly MobileVoiceRequest[]
  onVoiceRequestComplete?: (request: MobileVoiceRequest) => void
  voiceOwnerKey?: string
  conformanceTranscript?: string
  transcribe?: (audio: VoiceAudio) => Promise<string>
}) {
  const voiceRunRef = useRef(0)
  const voiceOwnerSessionIdRef = useRef('')
  const voiceOwnerSurfaceKeyRef = useRef(voiceOwnerKey)
  // the composer text and checkpoint state for the active dictation run.
  const voiceCaptureRef = useRef<VoiceCaptureSession | null>(null)
  const voiceBaseDraftRef = useRef('')
  const voiceBaseDictatedViaVoiceRef = useRef(false)
  const voiceRequestHandledTokensRef = useRef(new Set<number>())
  const pendingVoiceSubmitRef = useRef<MobileVoiceRequest | null>(null)
  const pendingLocalVoiceStopRef = useRef<{ sessionId: string; submit: boolean } | null>(null)
  const voiceStartingRef = useRef(false)
  const voicePressStartedRef = useRef(false)
  const voicePressStartedWhileRecordingRef = useRef(false)
  const voiceTouchHandledRef = useRef(false)
  const onVoiceRequestCompleteRef = useLatestRef(onVoiceRequestComplete)

  const voice = useVoiceTranscription({
    sessionId,
    ownerKey: voiceOwnerKey,
    sttEngine,
    customDictionary,
    conformanceTranscript,
    transcribe,
    onRecordStart: () => {
      const activeSessionId = sessionIdRef.current
      const pending = pendingVoiceSubmitRef.current
      if (pending?.sessionId === activeSessionId) {
        pendingVoiceSubmitRef.current = null
        void stopVoiceForRequest(pending)
      } else {
        stopLocalVoiceAfterStart(activeSessionId)
      }
    },
    onTranscript: (liveText) => {
      const capture = voiceCaptureRef.current
      if (!capture) return
      const text = applyVoiceCaptureTranscript(capture, liveText)
      if (sessionIdRef.current === capture.sessionId) updateDraft(text, true)
      else stashComposerDraft(capture.sessionId, { ...getComposerDraft(capture.sessionId), draft: text, dictatedViaVoice: true })
    },
    onFinish: (text) => {
      const capture = voiceCaptureRef.current
      voiceCaptureRef.current = null
      if (!capture || !text) return
      const draft = applyVoiceCaptureTranscript(capture, text)
      stashComposerDraft(capture.sessionId, { ...getComposerDraft(capture.sessionId), draft, dictatedViaVoice: true })
      flushComposerDrafts()
      flushDraftLibrary()
    },
    onError: (err) => {
      void recoverVoiceError(err, sessionIdRef.current)
    },
  })

  const promoteVoiceRef = useLatestRef(voice.promoteSession)
  useEffect(() => subscribeMobileVoiceSessionPromotion((from, to) => {
    promoteVoiceRef.current(from, to)
    if (voiceOwnerSessionIdRef.current === from) voiceOwnerSessionIdRef.current = to
    if (voiceCaptureRef.current?.sessionId === from) voiceCaptureRef.current.sessionId = to
    if (pendingVoiceSubmitRef.current?.sessionId === from) pendingVoiceSubmitRef.current = { ...pendingVoiceSubmitRef.current, sessionId: to }
    if (pendingLocalVoiceStopRef.current?.sessionId === from) pendingLocalVoiceStopRef.current.sessionId = to
  }), [promoteVoiceRef])

  const voicePhase = voice.phase
  const voiceBusy =
    voicePhase === 'checking' ||
    voicePhase === 'downloading' ||
    voicePhase === 'starting' ||
    voicePhase === 'stopping'
  const voiceRecording = voicePhase === 'recording' || voicePhase === 'stopping'
  const voiceVisuallyActive = useIsMobileVoiceRecording(sessionId)
  const voiceSendReady = voicePhase === 'recording'
  const canOpenVoice = canOpenVoiceBase && voice.available && !voiceBusy
  const voiceButtonDisabled = !canOpenVoice && !voiceRecording && !voiceBusy && !voiceVisuallyActive

  function voiceIsRecordingNow() {
    const phase = voice.getPhase()
    return phase === 'recording' || phase === 'stopping'
  }

  function voiceIsBusyNow() {
    const phase = voice.getPhase()
    return phase === 'checking' || phase === 'downloading' || phase === 'starting' || phase === 'stopping'
  }

  function completeVoiceRequest(request: MobileVoiceRequest) {
    onVoiceRequestCompleteRef.current?.(request)
  }

  const onAgentTap = useStableCallback((referencedSessionId: string): boolean => {
    const capture = voiceCaptureRef.current
    if (!capture || (!voiceIsRecordingNow() && !voiceIsBusyNow() && !voiceStartingRef.current)) {
      return false
    }
    const currentDraft =
      sessionIdRef.current === capture.sessionId
        ? draftRef.current
        : getComposerDraft(capture.sessionId).draft
    const { draft: nextDraft } = applyVoiceCaptureAgentTap(capture, currentDraft, referencedSessionId)
    if (sessionIdRef.current === capture.sessionId) {
      updateDraft(nextDraft, true)
    } else {
      stashComposerDraft(capture.sessionId, {
        ...getComposerDraft(capture.sessionId),
        draft: nextDraft,
        dictatedViaVoice: true,
      })
    }
    return true
  })

  const onAgentDoubleTapRevert = useStableCallback((): boolean => {
    const capture = voiceCaptureRef.current
    if (!capture || (!voiceIsRecordingNow() && !voiceIsBusyNow() && !voiceStartingRef.current)) {
      return false
    }
    const revertedDraft = revertVoiceCaptureDoubleTap(capture)
    if (revertedDraft == null) return true
    const nextDictated = Boolean(revertedDraft.trim()) || voiceBaseDictatedViaVoiceRef.current
    if (sessionIdRef.current === capture.sessionId) {
      updateDraft(revertedDraft, nextDictated)
    } else {
      stashComposerDraft(capture.sessionId, {
        ...getComposerDraft(capture.sessionId),
        draft: revertedDraft,
        dictatedViaVoice: nextDictated,
      })
    }
    return true
  })

  useEffect(
    () =>
      registerMobileVoiceAgentTapHandlers({
        onAgentTap,
        onAgentDoubleTapRevert,
      }),
    [onAgentDoubleTapRevert, onAgentTap]
  )

  const notifyVoiceManualEdit = useStableCallback((text: string) => {
    const capture = voiceCaptureRef.current
    if (!capture || capture.sessionId !== sessionIdRef.current) return
    if (!voiceIsRecordingNow() && !voiceIsBusyNow() && !voiceStartingRef.current) return
    applyVoiceCaptureManualEdit(capture, text)
  })

  const cancelVoice = useCallback(async () => {
    voiceStartingRef.current = false
    pendingVoiceSubmitRef.current = null
    pendingLocalVoiceStopRef.current = null
    voiceRunRef.current += 1
    voiceOwnerSessionIdRef.current = ''
    // dismissal ends capture through the same final transcript checkpoint it
    // always had — but via abandon, not finish: finish awaits the engine
    // stop, so a hung engine left the cancel tap hanging with it. abandon
    // resets preemptively and returns the joined text for the checkpoint.
    const text = await voice.abandon()
    const capture = voiceCaptureRef.current
    voiceCaptureRef.current = null
    if (!capture || !text) return
    const draft = applyVoiceCaptureTranscript(capture, text)
    stashComposerDraft(capture.sessionId, { ...getComposerDraft(capture.sessionId), draft, dictatedViaVoice: true })
    flushComposerDrafts()
    flushDraftLibrary()
  }, [voice])

  async function recoverVoiceError(error: unknown, voiceSessionId: string) {
    if (sessionIdRef.current !== voiceSessionId) return
    const pendingSubmit = pendingVoiceSubmitRef.current
    voiceStartingRef.current = false
    pendingVoiceSubmitRef.current = null
    pendingLocalVoiceStopRef.current = null
    voiceRunRef.current += 1
    voiceOwnerSessionIdRef.current = ''
    voiceCaptureRef.current = null
    setControlError(error instanceof Error ? error.message : String(error))
    await voice.cancel()
    if (pendingSubmit?.sessionId === voiceSessionId) completeVoiceRequest(pendingSubmit)
  }

  // `voiceRun` + `voiceSessionId` are the recording's run and owning session,
  // captured BEFORE the async stop (transcriber flush / waitForVoiceTranscript).
  // re-check them at the write boundary: the shared composer can switch sessions
  // or a new recording can start during the await, and either must abort the
  // write — otherwise the source transcript lands in the destination draft. the
  // run is unique per recording, so a run mismatch catches a superseding
  // recording even when the session refs already describe the new one.
  function commitVoiceTranscript(text: string, voiceRun: number, voiceSessionId: string) {
    if (voiceRunRef.current !== voiceRun || sessionIdRef.current !== voiceSessionId) return
    const capture = voiceCaptureRef.current
    const nextDraft = capture
      ? applyVoiceCaptureTranscript(capture, text)
      : appendVoiceTranscript(voiceBaseDraftRef.current, text)
    updateDraft(nextDraft, true)
  }

  // dictation never focuses the composer: the mic fills the draft and leaves the
  // keyboard where it was, as the split view's mic always did.
  async function startVoice() {
    if (!voiceRecording && refuseVoiceStart()) return
    if (voiceOwnerSessionIdRef.current &&
        (voiceOwnerSessionIdRef.current !== sessionIdRef.current || voiceOwnerSurfaceKeyRef.current !== voiceOwnerKey)) {
      await voice.finish()
      voiceOwnerSessionIdRef.current = ''
    } else if (!canOpenVoice || voiceRecording || voiceStartingRef.current) return
    voiceOwnerSessionIdRef.current = sessionIdRef.current
    voiceOwnerSurfaceKeyRef.current = voiceOwnerKey
    voiceRunRef.current += 1
    voiceStartingRef.current = true
    // snapshot the typed-so-far draft; live interim results stream onto this.
    voiceBaseDraftRef.current = draftRef.current
    voiceCaptureRef.current = createVoiceCaptureSession(sessionIdRef.current, draftRef.current)
    voiceBaseDictatedViaVoiceRef.current = draftDictatedViaVoiceRef.current
    setControlError('')
    await whileVoiceStarting(voiceStartingRef, () => voice.start())
  }

  async function stopVoice({
    waitForTranscript = false,
  }: {
    waitForTranscript?: boolean
  } = {}) {
    if (!voiceIsRecordingNow()) return
    const voiceRun = voiceRunRef.current
    const capture = voiceCaptureRef.current
    const initialSessionId = voiceOwnerSessionIdRef.current
    const transcriptText = await voice.stop({ waitForTranscript })
    if (voiceRunRef.current !== voiceRun) return
    const voiceSessionId = capture?.sessionId ?? initialSessionId
    if (sessionIdRef.current !== voiceSessionId) {
      if (transcriptText) {
        const nextDraft = capture
          ? applyVoiceCaptureTranscript(capture, transcriptText)
          : appendVoiceTranscript(voiceBaseDraftRef.current, transcriptText)
        stashComposerDraft(voiceSessionId, { ...getComposerDraft(voiceSessionId), draft: nextDraft, dictatedViaVoice: true })
      }
      voiceCaptureRef.current = null
      await voice.cancel()
      return
    }
    if (transcriptText) {
      commitVoiceTranscript(transcriptText, voiceRun, voiceSessionId)
    }
    voiceCaptureRef.current = null
    voiceRunRef.current = voiceRun + 1
    voiceOwnerSessionIdRef.current = ''
    await voice.cancel()
    flushComposerDrafts()
    flushDraftLibrary()
  }

  async function stopVoiceAndSubmit(request: MobileVoiceRequest) {
    if (request.sessionId !== sessionIdRef.current) return
    if (!voiceIsRecordingNow()) {
      if (voiceIsBusyNow() || voiceStartingRef.current) {
        pendingVoiceSubmitRef.current = request
        return
      }
      completeVoiceRequest(request)
      return
    }
    const capture = voiceCaptureRef.current
    await stopVoice({ waitForTranscript: true })
    if ((capture?.sessionId ?? request.sessionId) === sessionIdRef.current) {
      await submitText(draftRef.current, attachmentsRef.current, true)
    }
    completeVoiceRequest(request)
  }

  async function stopVoiceAndCancel(request: MobileVoiceRequest) {
    if (request.sessionId !== sessionIdRef.current) return
    if (!voiceIsRecordingNow()) {
      if (voiceIsBusyNow() || voiceStartingRef.current) {
        pendingVoiceSubmitRef.current = request
        return
      }
      completeVoiceRequest(request)
      return
    }
    await cancelVoice()
    completeVoiceRequest(request)
  }

  async function stopVoiceAndKeep(request: MobileVoiceRequest) {
    if (request.sessionId !== sessionIdRef.current) return
    if (!voiceIsRecordingNow()) {
      if (voiceIsBusyNow() || voiceStartingRef.current) {
        pendingVoiceSubmitRef.current = request
        return
      }
      completeVoiceRequest(request)
      return
    }
    await stopVoice({ waitForTranscript: true })
    completeVoiceRequest(request)
  }

  async function stopVoiceForRequest(request: MobileVoiceRequest) {
    if (request.action === 'stop-submit') {
      await stopVoiceAndSubmit(request)
    } else if (request.action === 'stop-keep') {
      await stopVoiceAndKeep(request)
    } else if (request.action === 'stop-cancel') {
      await stopVoiceAndCancel(request)
    }
  }

  function stopLocalVoiceAfterStart(voiceSessionId: string) {
    const pending = pendingLocalVoiceStopRef.current
    if (!pending || pending.sessionId !== voiceSessionId) return
    pendingLocalVoiceStopRef.current = null
    void stopVoiceFromLocalPress(pending.submit)
  }

  function toggleVoice() {
    if (voiceRecording) {
      void stopVoiceFromLocalPress(false)
      return
    }
    if (voiceBusy) {
      void cancelVoice()
      return
    }
    void startVoice()
  }

  function handleVoicePressIn() {
    voiceTouchHandledRef.current = true
    voicePressStartedRef.current = false
    voicePressStartedWhileRecordingRef.current = false

    if (voiceButtonDisabled) return

    if (voiceIsRecordingNow()) {
      voicePressStartedWhileRecordingRef.current = true
      return
    }
    if (voiceIsBusyNow() || voiceStartingRef.current) return
    if (!canOpenVoice) return

    void One.Haptics.selection()
    void startVoice()
    voicePressStartedRef.current = true
  }

  function handleVoicePressOut(heldMs: number) {
    const held = voicePressStartedRef.current && heldMs >= VOICE_HOLD_TO_TALK_MS
    const stopTapRecording = voicePressStartedWhileRecordingRef.current
    voicePressStartedRef.current = false
    voicePressStartedWhileRecordingRef.current = false

    if (stopTapRecording) {
      void stopVoiceFromLocalPress(false)
      setTimeout(() => {
        voiceTouchHandledRef.current = false
      }, 0)
      return
    }
    if (held) {
      void stopVoiceFromLocalPress(true)
    }
    setTimeout(() => {
      voiceTouchHandledRef.current = false
    }, 0)
  }

  function handleVoiceAccessibilityPress() {
    if (voiceTouchHandledRef.current) {
      voiceTouchHandledRef.current = false
      return
    }
    if (!voiceRecording && !voiceBusy && canOpenVoice) void One.Haptics.selection()
    toggleVoice()
  }

  async function stopVoiceFromLocalPress(submitAfter: boolean) {
    const activeSessionId = sessionIdRef.current
    if (!activeSessionId) return
    if (!voiceIsRecordingNow()) {
      if (voiceIsBusyNow() || voiceStartingRef.current) {
        pendingLocalVoiceStopRef.current = { sessionId: activeSessionId, submit: submitAfter }
      }
      return
    }
    const capture = voiceCaptureRef.current
    await stopVoice({
      waitForTranscript: submitAfter,
    })
    if (submitAfter && (capture?.sessionId ?? activeSessionId) === sessionIdRef.current) {
      await submitText(draftRef.current, attachmentsRef.current, true)
    }
  }

  async function stopVoiceForConfirmation() {
    if (!voiceIsRecordingNow()) return undefined
    const capture = voiceCaptureRef.current
    const initialSessionId = voiceOwnerSessionIdRef.current
    const baseDraft = voiceBaseDraftRef.current
    const baseDictatedViaVoice = voiceBaseDictatedViaVoiceRef.current
    const voiceSessionId = capture?.sessionId ?? initialSessionId
    // cancel through abandon (not stop): the red X must reset even while an
    // engine stop is hung. the checkpoint lands in the draft store, which the
    // confirm dialog reads — the live ref mirror converges a render later.
    await cancelVoice()
    if (voiceSessionId !== sessionIdRef.current) return undefined
    return {
      sessionId: voiceSessionId,
      baseDraft,
      dictatedDraft: getComposerDraft(voiceSessionId).draft,
      baseDictatedViaVoice,
    }
  }

  const pendingVoiceRequests = useMemo(
    () => voiceRequests ?? (voiceRequest ? [voiceRequest] : EMPTY_VOICE_REQUESTS),
    [voiceRequest, voiceRequests]
  )

  useEffect(() => {
    if (!hasSendTarget) return
    const requests = pendingVoiceRequests
      .filter((request) => request.sessionId === sessionId)
      .sort((a, b) => a.token - b.token)
    for (const request of requests) {
      if (voiceRequestHandledTokensRef.current.has(request.token)) continue
      voiceRequestHandledTokensRef.current.add(request.token)
      if (request.action === 'focus') {
        inputRef.current?.focus()
        completeVoiceRequest(request)
      } else if (request.action === 'start') {
        void startVoice()
        completeVoiceRequest(request)
      } else if (request.action === 'stop-submit') {
        void stopVoiceAndSubmit(request)
      } else if (request.action === 'stop-keep') {
        void stopVoiceAndKeep(request)
      } else {
        void stopVoiceAndCancel(request)
      }
    }
  }, [hasSendTarget, pendingVoiceRequests, sessionId])

  // the press handlers close over this render's voice state; the chrome holds
  // them, so a new identity per composer render re-rendered its native menus.
  const onVoiceAccessibilityPress = useStableCallback(handleVoiceAccessibilityPress)
  const onVoicePressIn = useStableCallback(handleVoicePressIn)
  const onVoicePressOut = useStableCallback(handleVoicePressOut)
  return {
    voicePhase,
    voiceAvailable: voice.available,
    voiceBusy,
    voiceRecording,
    voiceVisuallyActive,
    voiceSendReady,
    voiceButtonDisabled,
    stopVoice,
    handleVoiceAccessibilityPress: onVoiceAccessibilityPress,
    handleVoicePressIn: onVoicePressIn,
    handleVoicePressOut: onVoicePressOut,
    stopVoiceForConfirmation,
    cancelVoice,
    notifyVoiceManualEdit,
  }
}

