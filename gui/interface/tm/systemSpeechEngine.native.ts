import { One } from 'one'

type SystemSpeechState =
  | { phase: 'requesting-permission' }
  | { phase: 'recording' }
  | { phase: 'done'; text: string }
  | { phase: 'idle' }
  | { phase: 'error'; message: string }

type SystemSpeechCallbacks = {
  onStateChange: (state: SystemSpeechState) => void
  onTranscript?: (text: string) => void
}

type SystemSpeechEngineOptions = {
  language?: string
  startTimeoutMs?: number
  contextualStrings?: readonly string[] | null
}

const DEFAULT_START_TIMEOUT_MS = 4000
const FAILED_TO_START = 'System speech recognition did not start. Check microphone permission.'

export function isSystemSpeechAvailable() {
  try {
    return One.Speech.isAvailable()
  } catch {
    return false
  }
}

export function createSystemSpeechEngine({
  language = 'en-US',
  startTimeoutMs = DEFAULT_START_TIMEOUT_MS,
  contextualStrings,
}: SystemSpeechEngineOptions = {}) {
  let callbacks: SystemSpeechCallbacks | null = null
  let transcript = ''
  let starting = false
  let recognizing = false
  let stopping = false
  let reachedRecording = false
  let startGeneration = 0
  let session: ReturnType<typeof One.Speech.start> | null = null
  let stopResolver: ((text: string) => void) | null = null
  let startTimer: ReturnType<typeof setTimeout> | null = null

  function clearStartTimer() {
    if (startTimer) clearTimeout(startTimer)
    startTimer = null
  }

  function emit(state: SystemSpeechState) {
    callbacks?.onStateChange(state)
  }

  function finish(text: string) {
    clearStartTimer()
    starting = false
    recognizing = false
    stopping = false
    session = null
    const resolve = stopResolver
    stopResolver = null
    resolve?.(text)
  }

  function complete() {
    const text = transcript.trim()
    emit(text ? { phase: 'done', text } : reachedRecording
      ? { phase: 'idle' }
      : { phase: 'error', message: FAILED_TO_START })
    finish(text)
  }

  return {
    async startRecording(nextCallbacks: SystemSpeechCallbacks) {
      const generation = ++startGeneration
      session?.abort()
      finish('')
      callbacks = nextCallbacks
      transcript = ''
      reachedRecording = false
      starting = true
      emit({ phase: 'requesting-permission' })
      const permission = await One.Speech.requestPermissions()
      if (generation !== startGeneration || !starting || stopping) return
      if (!permission.granted) {
        emit({
          phase: 'error',
          message: permission.restricted
            ? 'System speech recognition is restricted on this device.'
            : 'System speech recognition permission was not granted.',
        })
        finish('')
        return
      }

      const context = [...(contextualStrings ?? [])].map((word) => word.trim()).filter(Boolean)
      try {
        startTimer = setTimeout(() => {
          if (recognizing) return
          session?.abort()
          emit({ phase: 'error', message: FAILED_TO_START })
          finish(transcript.trim())
        }, startTimeoutMs)
        session = One.Speech.start({
          lang: language,
          contextualStrings: context.length ? context : undefined,
        }, (event) => {
          if (generation !== startGeneration || (!starting && !recognizing && !stopping)) return
          if (event.type === 'start') {
            starting = false
            recognizing = true
            reachedRecording = true
            clearStartTimer()
            emit({ phase: 'recording' })
            return
          }
          if (event.transcript && event.transcript !== transcript) {
            transcript = event.transcript
            callbacks?.onTranscript?.(transcript)
          }
          if (event.type === 'end') {
            complete()
          } else if (event.type === 'error') {
            const text = transcript.trim()
            emit({ phase: 'error', message: event.message || (reachedRecording
              ? 'System speech recognition failed.'
              : FAILED_TO_START) })
            finish(text)
          }
        })
      } catch (error) {
        emit({ phase: 'error', message: error instanceof Error ? error.message : String(error) })
        finish(transcript.trim())
      }
    },

    async stopRecording(nextCallbacks?: Partial<SystemSpeechCallbacks>) {
      if (nextCallbacks) callbacks = { ...callbacks, ...nextCallbacks } as SystemSpeechCallbacks
      if (!starting && !recognizing && !stopping) {
        const text = transcript.trim()
        emit(text ? { phase: 'done', text } : { phase: 'idle' })
        return text
      }
      stopping = true
      if (!session) {
        startGeneration += 1
        emit({ phase: 'idle' })
        finish('')
        return ''
      }
      return await new Promise<string>((resolve) => {
        stopResolver = resolve
        try {
          session?.stop()
        } catch {
          complete()
        }
      })
    },

    cancel() {
      startGeneration += 1
      session?.abort()
      transcript = ''
      emit({ phase: 'idle' })
      finish('')
    },
  }
}
