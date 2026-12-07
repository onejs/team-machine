import { useCallback, useEffect, useId, useState } from 'react'
import { nextMobileVoiceRequestToken } from './mobileVoiceActivity'
import type { MobileVoiceRequest } from './useComposerVoice'

export type PipVoice = {
  active: boolean
  sessionId: string
  surfaceId: string
  requests: readonly MobileVoiceRequest[]
  start: () => void
  stopAndSend: () => void
  close: () => void
  complete: (request: MobileVoiceRequest) => void
  submit: (text: string) => Promise<void>
}

// floating surfaces own visibility and requests; the shared composer owns capture,
// editing, persistence, keyboard gestures and guarded sends.
export function usePipVoice({ sessionId, onSend, enabled = true }: {
  sessionId?: string
  onSend: (text: string) => Promise<void> | void
  enabled?: boolean
}): PipVoice {
  const surfaceId = useId()
  const ownerId = sessionId || `voice:${surfaceId}`
  const [active, setActive] = useState(false)
  const [requests, setRequests] = useState<MobileVoiceRequest[]>([])
  const issue = useCallback((action: MobileVoiceRequest['action']) => {
    setRequests((previous) => [...previous, {
      token: nextMobileVoiceRequestToken(), sessionId: ownerId, action,
    }])
  }, [ownerId])
  const start = useCallback(() => {
    setActive(true)
    issue('start')
  }, [issue])
  const stopAndSend = useCallback(() => issue('stop-submit'), [issue])
  const close = useCallback(() => setActive(false), [])
  const complete = useCallback((request: MobileVoiceRequest) => {
    setRequests((previous) => previous.filter((item) => item.token !== request.token))
  }, [])
  const submit = useCallback(async (text: string) => {
    await onSend(text)
    setActive(false)
  }, [onSend])
  useEffect(() => {
    setActive(false)
    setRequests([])
  }, [ownerId])
  useEffect(() => {
    if (!enabled) setActive(false)
  }, [enabled])
  return { active: active && enabled, sessionId: ownerId, surfaceId, requests, start, stopAndSend, close, complete, submit }
}
