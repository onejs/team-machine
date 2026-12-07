import { useEffect, useInsertionEffect, useRef, useState } from 'react'
import { useLatestRef } from './useStableCallback'
import { setMobileVoiceRecorderActive } from './mobileVoiceActivity'
import { createVoiceCapture } from './voiceCapture'
import type { UseVoiceTranscriptionOptions, VoicePhase, VoiceTranscription } from './voiceCaptureTypes'

// a browser records the whole utterance and the daemon transcribes it on stop,
// so there are no partials: the transcript arrives once, from stop()
export function useVoiceTranscription({
  sessionId,
  ownerKey,
  transcribe,
  onFinish,
  onRecordStart,
  onError,
}: UseVoiceTranscriptionOptions = {}): VoiceTranscription {
  const [capture] = useState(createVoiceCapture)
  // the server has no microphone; asking only after mount keeps hydration stable
  const [available, setAvailable] = useState(false)
  const [phase, setPhaseState] = useState<VoicePhase>('idle')
  const [error, setError] = useState('')
  const phaseRef = useRef<VoicePhase>('idle')
  const runRef = useRef(0)
  const ownerSessionIdRef = useRef('')
  const promotedSessionIdRef = useRef<string | undefined>(undefined)
  const boundSessionIdRef = useRef(sessionId)
  const stoppingRef = useRef<Promise<string> | null>(null)
  const finishRef = useRef<() => Promise<void>>(async () => {})
  const sessionIdRef = useLatestRef(sessionId ?? '')
  const transcribeRef = useLatestRef(transcribe)
  const onFinishRef = useLatestRef(onFinish)
  const onRecordStartRef = useLatestRef(onRecordStart)
  const onErrorRef = useLatestRef(onError)

  useEffect(() => setAvailable(!!capture?.isAvailable()), [capture])

  function setPhase(next: VoicePhase) {
    phaseRef.current = next
    setPhaseState(next)
    if (ownerSessionIdRef.current) {
      setMobileVoiceRecorderActive(ownerSessionIdRef.current, next === 'recording', ownerKey, next !== 'idle')
    }
  }

  function fail(err: unknown) {
    const message = err instanceof Error ? err.message : String(err)
    setError(message)
    onErrorRef.current?.(message)
  }

  async function start() {
    if (!capture || phaseRef.current !== 'idle') return
    const run = ++runRef.current
    ownerSessionIdRef.current = sessionIdRef.current
    setError('')
    setPhase('starting')
    try {
      await capture.start()
    } catch (err) {
      capture.cancel()
      if (runRef.current !== run) return
      setPhase('idle')
      fail(err)
      return
    }
    if (runRef.current !== run) {
      capture.cancel()
      return
    }
    setPhase('recording')
    onRecordStartRef.current?.()
  }

  async function stopCapture(): Promise<string> {
    if (!capture || phaseRef.current !== 'recording') return ''
    const run = runRef.current
    setPhase('stopping')
    try {
      const audio = await capture.stop()
      if (!audio || runRef.current !== run) return ''
      const text = (await transcribeRef.current?.(audio))?.trim() ?? ''
      return runRef.current === run ? text : ''
    } catch (err) {
      if (runRef.current === run) fail(err)
      return ''
    }
  }

  function stop() {
    if (stoppingRef.current) return stoppingRef.current
    const pending = stopCapture().finally(() => {
      if (stoppingRef.current === pending) stoppingRef.current = null
    })
    stoppingRef.current = pending
    return pending
  }

  async function cancel() {
    runRef.current += 1
    capture?.cancel()
    setPhase('idle')
    ownerSessionIdRef.current = ''
  }

  async function finish() {
    if (phaseRef.current === 'idle') return
    const run = runRef.current
    const text = await stop()
    if (runRef.current !== run) return
    onFinishRef.current?.(text)
    await cancel()
  }
  useInsertionEffect(() => {
    finishRef.current = finish
  })

  useEffect(() => () => void finishRef.current(), [ownerKey])

  useEffect(() => {
    if (boundSessionIdRef.current === sessionId) return
    boundSessionIdRef.current = sessionId
    if (promotedSessionIdRef.current === sessionId) {
      promotedSessionIdRef.current = undefined
      return
    }
    void finishRef.current()
  }, [sessionId])

  return {
    phase,
    available,
    progress: 0,
    isRecording: phase === 'starting' || phase === 'recording',
    isBusy: phase === 'starting' || phase === 'stopping',
    error,
    start,
    stop,
    cancel,
    // the audio is only words once the daemon has it, so a dismissal keeps none
    abandon: async () => {
      await cancel()
      return ''
    },
    reset: () => void cancel(),
    finish,
    getPhase: () => phaseRef.current,
    promoteSession: (from, to) => {
      if (ownerSessionIdRef.current !== from) return
      ownerSessionIdRef.current = to
      promotedSessionIdRef.current = to
    },
  }
}
