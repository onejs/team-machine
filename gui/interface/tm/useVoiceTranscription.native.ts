import { One } from 'one'
import { useEffect, useInsertionEffect, useRef, useState } from 'react'
import { useLatestRef } from './useStableCallback'
import * as fluidSpeech from '~/features/voice/fluidSpeech'
import { recordPacedDiagnosticEvent } from '~/features/tm/diagnostics'
import { useTeamMachineSpeechConfig } from '~/features/tm/store'
import { registerMobileVoiceRecorderFinish, setMobileVoiceRecorderActive } from './mobileVoiceActivity'
import { createSystemSpeechEngine } from './systemSpeechEngine'
import { isOnDeviceSttEngine, normalizeSttEngine, type OnDeviceSttEngineId, type SttEngineId } from './sttTypes'
import type { UseVoiceTranscriptionOptions, VoicePhase, VoiceTranscription } from './voiceCaptureTypes'

// a stop whose engine never calls back (a native promise dropped while the
// app was suspended, an upload stalled past any socket timeout) must still
// release the hook. this deadline also covers system speech after it stops
// the mic and waits for the final recognition result. cancel() and abandon()
// reset preemptively.
const VOICE_STOP_TIMEOUT_MS = 15000
// coalesce SFSpeechRecognizer's rapid syllable callbacks so long dictations do
// not commit and re-layout the glass composer 10+ times per second.
const SYSTEM_SPEECH_PARTIAL_THROTTLE_MS = 250

function settleVoiceStopWithTimeout(
  settle: () => Promise<string>,
  onTimeout: () => string,
  timeoutMs: number,
): Promise<string> {
  let timer: ReturnType<typeof setTimeout> | null = null
  const timeout = new Promise<string>((resolve) => {
    timer = setTimeout(() => resolve(onTimeout()), timeoutMs)
  })
  const clearTimer = () => {
    if (timer) {
      clearTimeout(timer)
      timer = null
    }
  }
  return Promise.race([settle().finally(clearTimer), timeout.finally(clearTimer)])
}

// headless speech-to-text recording and transcription hook.
// manages engine selection (on-device Parakeet Ultra or Phonon-2, system speech),
// audio capture, transcription streams, and phase transitions.
export function useVoiceTranscription({
  sessionId,
  ownerKey,
  sttEngine,
  customDictionary,
  conformanceTranscript,
  onFinish,
  onRecordStart,
  onTranscript,
  onError,
}: UseVoiceTranscriptionOptions = {}): VoiceTranscription {
  const speechConfig = useTeamMachineSpeechConfig()
  const resolvedSttEngine = sttEngine ?? normalizeSttEngine(speechConfig.stt_engine)
  const resolvedCustomDictionary = customDictionary ?? speechConfig.custom_dictionary ?? []

  const [phase, setPhaseState] = useState<VoicePhase>('idle')
  const [progress, setProgress] = useState(0)
  const [error, setError] = useState('')

  const phaseRef = useRef<VoicePhase>('idle')
  const runRef = useRef(0)
  const startingRef = useRef(false)
  // the composer owns displayed text and durable checkpoints through onTranscript.
  // keep capture text in one ref; a second state copy adds unused renders per partial.
  const joinedRef = useRef('')
  const partialThrottleRef = useRef<{
    timer: ReturnType<typeof setTimeout> | null
    pending: string | null
    lastEmitMs: number
  }>({ timer: null, pending: null, lastEmitMs: 0 })
  const abortRef = useRef<AbortController | null>(null)
  const onDeviceRef = useRef<{ model: OnDeviceSttEngineId; partials: { remove(): void } } | null>(null)
  const systemSpeechEngineRef = useRef<ReturnType<typeof createSystemSpeechEngine> | null>(null)
  const activeEngineRef = useRef<SttEngineId>('system-speech')

  const ownerSessionIdRef = useRef('')
  const boundSessionIdRef = useRef(sessionId)
  const promotedSessionIdRef = useRef<string | undefined>(undefined)
  const captureCallbacksRef = useRef({ onTranscript, onFinish })
  const finishRef = useRef<() => Promise<void>>(async () => {})
  const unregisterRecorderFinishRef = useRef<(() => void) | null>(null)
  const finishingRef = useRef<Promise<void> | null>(null)
  const stoppingRef = useRef<Promise<string> | null>(null)
  const ownerSurfaceKeyRef = useRef(ownerKey)
  const sessionIdRef = useLatestRef(sessionId ?? '')
  const onTranscriptRef = useLatestRef(onTranscript)
  const onRecordStartRef = useLatestRef(onRecordStart)
  const onErrorRef = useLatestRef(onError)

  const isRecording =
    phase === 'recording' ||
    phase === 'starting' ||
    phase === 'checking' ||
    phase === 'downloading'

  const isBusy =
    phase === 'checking' ||
    phase === 'downloading' ||
    phase === 'starting' ||
    phase === 'stopping'

  const startClockRef = useRef({ at: 0, recordingMs: null as number | null })
  const recordStarted = () => {
    startClockRef.current.recordingMs ??= Math.round(performance.now() - startClockRef.current.at)
    onRecordStartRef.current?.()
  }
  const setPhase = (next: VoicePhase) => {
    phaseRef.current = next
    setPhaseState(next)
    const activeSession = ownerSessionIdRef.current
    if (activeSession) {
      setMobileVoiceRecorderActive(activeSession, next === 'recording', ownerSurfaceKeyRef.current, next !== 'idle')
    }
  }

  const teardownVoice = async () => {
    const active = onDeviceRef.current
    onDeviceRef.current = null
    if (!active) return
    active.partials.remove()
    await settleNativePromise(fluidSpeech.cancelRecording())
  }

  const clearPartialThrottle = () => {
    const slot = partialThrottleRef.current
    if (slot.timer) {
      clearTimeout(slot.timer)
      slot.timer = null
    }
    slot.pending = null
    slot.lastEmitMs = 0
  }

  const flushPendingPartial = (run: number) => {
    const slot = partialThrottleRef.current
    if (slot.timer) {
      clearTimeout(slot.timer)
      slot.timer = null
    }
    const pending = slot.pending
    slot.pending = null
    if (!pending || runRef.current !== run || pending === joinedRef.current) return
    slot.lastEmitMs = Date.now()
    joinedRef.current = pending
    captureCallbacksRef.current.onTranscript?.(pending)
  }

  // bound the wait for a native transcription promise to settle.
  const cancel = async () => {
    clearPartialThrottle()
    unregisterRecorderFinishRef.current?.()
    unregisterRecorderFinishRef.current = null
    startingRef.current = false
    runRef.current += 1
    stoppingRef.current = null
    finishingRef.current = null
    abortRef.current?.abort()
    abortRef.current = null
    systemSpeechEngineRef.current?.cancel()
    systemSpeechEngineRef.current = null
    joinedRef.current = ''
    setProgress(0)
    setError('')
    setPhase('idle')
    void teardownVoice()
  }

  // instant cancel that keeps the transcript checkpoint: snapshot the joined
  // text, then reset through cancel(). the caller checkpoints the snapshot
  // into the draft, mirroring onFinish.
  const abandon = async (): Promise<string> => {
    const text = partialThrottleRef.current.pending || joinedRef.current
    await cancel()
    return text
  }

  const reset = () => {
    clearPartialThrottle()
    startingRef.current = false
    joinedRef.current = ''
    setProgress(0)
    setError('')
    setPhase('idle')
  }

  const recoverError = async (err: unknown, run: number) => {
    if (runRef.current !== run) return
    clearPartialThrottle()
    unregisterRecorderFinishRef.current?.()
    unregisterRecorderFinishRef.current = null
    startingRef.current = false
    runRef.current += 1
    abortRef.current?.abort()
    abortRef.current = null
    systemSpeechEngineRef.current?.cancel()
    systemSpeechEngineRef.current = null
    joinedRef.current = ''
    setProgress(0)
    const message = err instanceof Error ? err.message : String(err)
    setError(message)
    setPhase('idle')
    await teardownVoice()
    onErrorRef.current?.(message)
  }

  // A start that stops owning this hook (cancelled, or superseded by a newer
  // run) must still clear the phase it set. Leaving 'checking', 'downloading',
  // or 'starting' behind is not just a stale label: the composer paints the
  // busy state from it, so a start that never reached recording left the mic
  // looking unavailable with nothing running. A newer run owns the phase by
  // then, so only the run that still owns the hook resets it.
  const abandonStart = (run: number) => {
    if (runRef.current !== run) return
    startingRef.current = false
    setPhase('idle')
  }

  useEffect(() => {
    return () => { void finishRef.current() }
  }, [ownerKey])

  useEffect(() => {
    if (boundSessionIdRef.current === sessionId) return
    boundSessionIdRef.current = sessionId
    if (promotedSessionIdRef.current === sessionId) {
      promotedSessionIdRef.current = undefined
      return
    }
    void finishRef.current()
  }, [sessionId])

  useEffect(() => {
    return One.AppState.subscribe((state) => {
      if (state !== 'active') void finishRef.current()
    })
  }, [])

  const startOnDevice = async (run: number, model: OnDeviceSttEngineId) => {
    setPhase('starting')
    systemSpeechEngineRef.current?.cancel()
    systemSpeechEngineRef.current = null
    await teardownVoice()
    if (runRef.current !== run || !startingRef.current) {
      abandonStart(run)
      return
    }
    try {
      const partials = await fluidSpeech.startRecording(model, (text) => {
        if (runRef.current !== run || phaseRef.current !== 'recording') return
        const trimmed = text.trim()
        if (!trimmed || trimmed === joinedRef.current) return
        joinedRef.current = trimmed
        captureCallbacksRef.current.onTranscript?.(trimmed)
      })
      onDeviceRef.current = { model, partials }
      if (runRef.current !== run || !startingRef.current) {
        await teardownVoice()
        abandonStart(run)
        return
      }
      startingRef.current = false
      setPhase('recording')
      recordStarted()
    } catch (err) {
      startingRef.current = false
      if (runRef.current !== run) return
      await recoverError(err, run)
    }
  }

  const startSystemSpeech = async (run: number) => {
    // the composer answers the tap; audio is live about a quarter second later.
    setPhase('recording')
    systemSpeechEngineRef.current?.cancel()
    systemSpeechEngineRef.current = null
    await teardownVoice()
    if (runRef.current !== run || !startingRef.current) {
      abandonStart(run)
      return
    }

    const engine = createSystemSpeechEngine({
      contextualStrings: resolvedCustomDictionary,
    })
    systemSpeechEngineRef.current = engine

    try {
      await engine.startRecording({
        onTranscript: (text) => {
          if (runRef.current !== run) return
          const trimmed = text.trim()
          if (!trimmed || trimmed === joinedRef.current) return
          const slot = partialThrottleRef.current
          const elapsed = Date.now() - slot.lastEmitMs
          if (elapsed >= SYSTEM_SPEECH_PARTIAL_THROTTLE_MS) {
            if (slot.timer) {
              clearTimeout(slot.timer)
              slot.timer = null
            }
            slot.pending = null
            slot.lastEmitMs = Date.now()
            joinedRef.current = trimmed
            captureCallbacksRef.current.onTranscript?.(trimmed)
            return
          }
          slot.pending = trimmed
          if (!slot.timer) {
            slot.timer = setTimeout(
              () => flushPendingPartial(run),
              SYSTEM_SPEECH_PARTIAL_THROTTLE_MS - elapsed,
            )
          }
        },
        onStateChange: (state) => {
          if (runRef.current !== run) return
          switch (state.phase) {
            case 'recording':
              startingRef.current = false
              recordStarted()
              break
            case 'done':
              startingRef.current = false
              clearPartialThrottle()
              if (state.text.trim()) {
                joinedRef.current = state.text.trim()
                captureCallbacksRef.current.onTranscript?.(joinedRef.current)
              }
              setPhase('stopping')
              break
            case 'idle':
              startingRef.current = false
              setPhase('idle')
              break
            case 'error':
              void recoverError(state.message, run)
              break
          }
        },
      })
    } catch (sysErr) {
      if (runRef.current !== run) return
      await recoverError(sysErr, run)
    }
  }

  const start = async () => {
    const clock = { at: performance.now(), recordingMs: null as number | null }
    if (finishingRef.current) await finishingRef.current
    if (phaseRef.current !== 'idle' || startingRef.current) return
    startClockRef.current = clock
    recordPacedDiagnosticEvent('voice.start', 2000, () => ({ engine: activeEngineRef.current, recordingMs: clock.recordingMs }))
    ownerSessionIdRef.current = sessionIdRef.current
    unregisterRecorderFinishRef.current?.()
    unregisterRecorderFinishRef.current = registerMobileVoiceRecorderFinish(sessionIdRef.current, () => finishRef.current())
    ownerSurfaceKeyRef.current = ownerKey
    captureCallbacksRef.current = { onTranscript: onTranscriptRef.current, onFinish }
    startingRef.current = true
    setError('')
    setProgress(0)
    joinedRef.current = ''

    if (conformanceTranscript) {
      const run = runRef.current + 1
      runRef.current = run
      startingRef.current = false
      setPhase('recording')
      captureCallbacksRef.current.onTranscript?.(conformanceTranscript)
      recordStarted()
      return
    }

    const engine = resolvedSttEngine
    const run = runRef.current + 1
    // claim the run before dispatching. every engine's start opens with the same
    // guard (`runRef.current !== run` abandons the start), so a run that is never
    // stored abandons itself: the phase stayed on 'starting' and the composer
    // painted the busy state forever. the conformance branch below always did
    // this; the engine dispatch paths never did.
    runRef.current = run

    if (isOnDeviceSttEngine(engine) && (await fluidSpeech.isModelSupported(engine))) {
      if (runRef.current !== run || !startingRef.current) {
        abandonStart(run)
        return
      }
      activeEngineRef.current = engine
      await startOnDevice(run, engine)
      return
    }
    if (runRef.current !== run || !startingRef.current) {
      abandonStart(run)
      return
    }
    activeEngineRef.current = 'system-speech'
    await startSystemSpeech(run)
  }

  const stopCapture = async (_options: {
    waitForTranscript?: boolean
  } = {}): Promise<string> => {
    const isCapturing =
      phaseRef.current === 'recording' ||
      phaseRef.current === 'starting' ||
      phaseRef.current === 'checking' ||
      phaseRef.current === 'downloading'
    if (!isCapturing) return joinedRef.current

    const run = runRef.current
    flushPendingPartial(run)
    // a hung stop outlives its run: cancel() resets preemptively and a new
    // recording can start while this stop's engine settle and 15s timeout are
    // still pending. snapshot this run's text now. every late resolution
    // below returns the snapshot once superseded, never the new run's live
    // text, and the timeout only aborts engines while it still owns the run.
    const textAtStop = joinedRef.current
    setPhase('stopping')
    return settleVoiceStopWithTimeout(
      () => settleEngineStop(run, textAtStop),
      () => {
        if (runRef.current !== run) return textAtStop
        // the engine never called back: abort what it holds so a late settle
        // resolves harmlessly, and finish with whatever text arrived.
        systemSpeechEngineRef.current?.cancel()
        systemSpeechEngineRef.current = null
        void teardownVoice()
        return joinedRef.current
      },
      VOICE_STOP_TIMEOUT_MS,
    )
  }

  const settleEngineStop = async (
    run: number,
    textAtStop: string,
  ): Promise<string> => {
    if (conformanceTranscript) {
      joinedRef.current = conformanceTranscript
      return conformanceTranscript
    }

    if (activeEngineRef.current === 'system-speech') {
      const engine = systemSpeechEngineRef.current
      if (!engine) return runRef.current === run ? joinedRef.current : textAtStop
      return new Promise<string>((resolve) => {
        let settled = false
        const done = (text: string) => {
          if (settled) return
          settled = true
          if (systemSpeechEngineRef.current === engine) {
            systemSpeechEngineRef.current = null
          }
          resolve(text)
        }
        engine.stopRecording({
          onStateChange: (state) => {
            if (runRef.current !== run) {
              done(textAtStop)
              return
            }
            switch (state.phase) {
              case 'done':
                clearPartialThrottle()
                if (state.text.trim()) {
                  joinedRef.current = state.text.trim()
                  captureCallbacksRef.current.onTranscript?.(joinedRef.current)
                }
                done(joinedRef.current)
                break
              case 'idle':
                done(joinedRef.current)
                break
              case 'error':
                void recoverError(state.message, run)
                done(joinedRef.current)
                break
            }
          },
        }).catch((err) => {
          if (runRef.current === run) {
            void recoverError(err, run)
          }
          done(runRef.current === run ? joinedRef.current : textAtStop)
        })
      })
    }

    // on-device engine: stop capture and transcribe the whole utterance
    const active = onDeviceRef.current
    onDeviceRef.current = null
    if (!active) return runRef.current === run ? joinedRef.current : textAtStop
    active.partials.remove()
    const text = (await fluidSpeech.stopRecording()).trim()
    if (runRef.current !== run) return textAtStop
    if (text) {
      joinedRef.current = text
      captureCallbacksRef.current.onTranscript?.(text)
    }
    return joinedRef.current
  }

  const stop = (options?: { waitForTranscript?: boolean }) => {
    if (stoppingRef.current) return stoppingRef.current
    const pending = stopCapture(options).finally(() => {
      if (stoppingRef.current === pending) stoppingRef.current = null
    })
    stoppingRef.current = pending
    return pending
  }

  const finish = (): Promise<void> => {
    if (finishingRef.current) return finishingRef.current
    if (phaseRef.current === 'idle') return Promise.resolve()
    const run = runRef.current
    const callbacks = captureCallbacksRef.current
    return settleRecordingFinish(
      run,
      runRef,
      finishingRef,
      () => stop({ waitForTranscript: true }),
      cancel,
      callbacks.onFinish,
    )
  }
  useInsertionEffect(() => {
    finishRef.current = finish
  }, [finish])

  return {
    phase,
    available: true,
    progress,
    isRecording,
    isBusy,
    error,
    start,
    stop,
    cancel,
    abandon,
    reset,
    finish,
    promoteSession: (from, to) => {
      if (ownerSessionIdRef.current !== from) return
      ownerSessionIdRef.current = to
      promotedSessionIdRef.current = to
    },
    getPhase: () => phaseRef.current,
  }
}

function settleRecordingFinish(
  run: number,
  runRef: { current: number },
  finishingRef: { current: Promise<void> | null },
  stop: () => Promise<string>,
  cancel: () => Promise<void>,
  onFinish: ((text: string) => void) | undefined,
): Promise<void> {
  const self: { current: Promise<void> | null } = { current: null }
  self.current = (async () => {
    try {
      const text = await stop()
      if (runRef.current === run) onFinish?.(text)
    } finally {
      if (runRef.current === run) await cancel()
      // a preemptive cancel may have started a newer finish while this one
      // was still awaiting its stop: only release our own registration.
      if (finishingRef.current === self.current) finishingRef.current = null
    }
  })()
  const finishing = self.current
  finishingRef.current = finishing
  return finishing
}

// a native call that never answers (a promise dropped while the app was
// suspended) must not hold the hook
function settleNativePromise(promise: Promise<unknown>) {
  return Promise.race([promise, new Promise<void>((resolve) => setTimeout(resolve, 1500))]).then(
    () => undefined,
  )
}
