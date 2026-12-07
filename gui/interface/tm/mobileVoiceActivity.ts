import { useCallback, useSyncExternalStore } from 'react'
import type { ComposerRecordingOwner } from './composerSurfaceRank'

type Listener<T> = (value: T) => void

type Emitter<T> = {
  value: T
  emit: (value: T) => void
  listen: (listener: Listener<T>) => () => void
}

type MobileVoiceActivity = {
  pttSessionId: string
  recorderSessionId: string
  recordingOwner: ComposerRecordingOwner | null
}

type RecorderFinish = { sessionId: string; finish: () => Promise<void> }
let recorderFinish: RecorderFinish | null = null

// mirrored composers must finish the capture that owns their shared draft.
export function registerMobileVoiceRecorderFinish(sessionId: string, finish: () => Promise<void>) {
  const registration = { sessionId, finish }
  recorderFinish = registration
  return () => {
    if (recorderFinish === registration) recorderFinish = null
  }
}

export async function finishMobileVoiceRecording(sessionId: string) {
  if (recorderFinish?.sessionId === sessionId) await recorderFinish.finish()
}

const IDLE_ACTIVITY: MobileVoiceActivity = { pttSessionId: '', recorderSessionId: '', recordingOwner: null }

function createEmitter<T>(initial: T): Emitter<T> {
  const listeners = new Set<Listener<T>>()
  const emitter: Emitter<T> = {
    value: initial,
    emit(value) {
      emitter.value = value
      for (const listener of [...listeners]) listener(value)
    },
    listen(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
  }
  return emitter
}

const mobileVoiceActivity = createEmitter<MobileVoiceActivity>(IDLE_ACTIVITY)

function emitActivity(next: MobileVoiceActivity) {
  const current = mobileVoiceActivity.value
  if (
    current.pttSessionId === next.pttSessionId &&
    current.recorderSessionId === next.recorderSessionId &&
    current.recordingOwner?.surfaceId === next.recordingOwner?.surfaceId &&
    current.recordingOwner?.sessionId === next.recordingOwner?.sessionId
  ) return
  mobileVoiceActivity.emit(next)
}

export function setMobileVoiceRecorderActive(
  sessionId: string, active: boolean, surfaceId: string | undefined, busy: boolean,
) {
  const current = mobileVoiceActivity.value
  emitActivity({
    ...current,
    recordingOwner: busy && surfaceId
      ? { surfaceId, sessionId }
      : current.recordingOwner?.surfaceId === surfaceId && current.recordingOwner?.sessionId === sessionId
        ? null
        : current.recordingOwner,
    recorderSessionId: active
      ? sessionId
      : current.recorderSessionId === sessionId
        ? ''
        : current.recorderSessionId,
  })
}

export function useIsMobileVoiceRecording(sessionId: string | undefined): boolean {
  const key = sessionId ?? ''
  const subscribe = useCallback((listener: () => void) => {
    return mobileVoiceActivity.listen(() => listener())
  }, [])
  const getSnapshot = useCallback(() => {
    const current = mobileVoiceActivity.value
    return !!key && (current.pttSessionId === key || current.recorderSessionId === key)
  }, [key])
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

const subscribeRecorderOwner = (listener: () => void) => mobileVoiceActivity.listen(listener)
const getRecorderOwner = () => mobileVoiceActivity.value.recordingOwner

export function useMobileVoiceRecorderOwner() {
  return useSyncExternalStore(subscribeRecorderOwner, getRecorderOwner, getRecorderOwner)
}

let voiceRequestToken = 0

export function nextMobileVoiceRequestToken() {
  voiceRequestToken += 1
  return voiceRequestToken
}

// launch confirmation promotes the same conversation, including its live capture.
const sessionPromotionListeners = new Set<(from: string, to: string) => void>()

export function subscribeMobileVoiceSessionPromotion(listener: (from: string, to: string) => void) {
  sessionPromotionListeners.add(listener)
  return () => { sessionPromotionListeners.delete(listener) }
}

export function promoteMobileVoiceSession(from: string, to: string) {
  if (recorderFinish?.sessionId === from) recorderFinish.sessionId = to
  for (const listener of sessionPromotionListeners) listener(from, to)
  const current = mobileVoiceActivity.value
  emitActivity({
    pttSessionId: current.pttSessionId === from ? to : current.pttSessionId,
    recorderSessionId: current.recorderSessionId === from ? to : current.recorderSessionId,
    recordingOwner: current.recordingOwner?.sessionId === from
      ? { ...current.recordingOwner, sessionId: to }
      : current.recordingOwner,
  })
}

export type MobileVoiceAgentTapHandlers = {
  onAgentTap: (referencedSessionId: string) => boolean
  onAgentDoubleTapRevert: () => boolean
}

let activeVoiceAgentTapHandlers: MobileVoiceAgentTapHandlers | null = null

export function registerMobileVoiceAgentTapHandlers(
  handlers: MobileVoiceAgentTapHandlers | null
) {
  activeVoiceAgentTapHandlers = handlers
  return () => {
    if (activeVoiceAgentTapHandlers === handlers) {
      activeVoiceAgentTapHandlers = null
    }
  }
}

export function handleMobileVoiceAgentTap(referencedSessionId: string): boolean {
  return activeVoiceAgentTapHandlers?.onAgentTap(referencedSessionId) ?? false
}

export function revertMobileVoiceAgentDoubleTap(): boolean {
  return activeVoiceAgentTapHandlers?.onAgentDoubleTapRevert() ?? false
}

