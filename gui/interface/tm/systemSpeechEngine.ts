type SystemSpeechState =
  | { phase: 'requesting-permission' }
  | { phase: 'recording' }
  | { phase: 'done'; text: string }
  | { phase: 'idle' }
  | { phase: 'error'; message: string }

type SystemSpeechRecognition = {
  lang: string
  continuous: boolean
  interimResults: boolean
  maxAlternatives: number
  start: () => void
  stop: () => void
  abort: () => void
  addEventListener: (eventName: string, listener: (event: any) => void) => void
}

type SystemSpeechRecognitionCtor = new () => SystemSpeechRecognition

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

export function isSystemSpeechAvailable() {
  return getSpeechRecognitionCtor() !== null
}

export function createSystemSpeechEngine({
  language = 'en-US',
  startTimeoutMs = DEFAULT_START_TIMEOUT_MS,
}: SystemSpeechEngineOptions = {}) {
  let recognition: SystemSpeechRecognition | null = null
  let transcript = ''
  let callbacks: SystemSpeechCallbacks | null = null
  let stopResolver: ((text: string) => void) | null = null
  let startTimer: ReturnType<typeof setTimeout> | null = null

  function clearStartTimer() {
    if (!startTimer) return
    clearTimeout(startTimer)
    startTimer = null
  }

  function emit(state: SystemSpeechState) {
    callbacks?.onStateChange(state)
  }

  function finish(text: string) {
    clearStartTimer()
    const resolve = stopResolver
    stopResolver = null
    recognition = null
    resolve?.(text)
  }

  return {
    async startRecording(nextCallbacks: SystemSpeechCallbacks) {
      const SpeechRecognition = getSpeechRecognitionCtor()
      if (!SpeechRecognition) {
        throw new Error('System speech recognition is unavailable in this runtime.')
      }

      callbacks = nextCallbacks
      transcript = ''
      stopResolver = null
      recognition?.abort()

      const instance = new SpeechRecognition()
      recognition = instance
      instance.lang = language
      instance.continuous = true
      instance.interimResults = true
      instance.maxAlternatives = 1

      let started = false
      instance.addEventListener('start', () => {
        if (recognition !== instance) return
        started = true
        clearStartTimer()
        emit({ phase: 'recording' })
      })
      instance.addEventListener('result', (event) => {
        if (recognition !== instance) return
        const next = transcriptFromResultEvent(event)
        if (!next || next === transcript) return
        transcript = next
        callbacks?.onTranscript?.(next)
      })
      instance.addEventListener('error', (event) => {
        if (recognition !== instance) return
        const message = event?.message || event?.error || 'System speech recognition failed.'
        emit({ phase: 'error', message: String(message) })
        finish(transcript)
      })
      instance.addEventListener('end', () => {
        if (recognition !== instance) return
        const text = transcript.trim()
        emit(text ? { phase: 'done', text } : { phase: 'idle' })
        finish(text)
      })

      emit({ phase: 'requesting-permission' })
      try {
        startTimer = setTimeout(() => {
          if (recognition !== instance || started) return
          recognition = null
          clearStartTimer()
          try {
            instance.abort()
          } catch {}
          emit({
            phase: 'error',
            message: 'System speech recognition did not start. Check microphone permission.',
          })
          finish(transcript)
        }, startTimeoutMs)
        instance.start()
      } catch (error) {
        clearStartTimer()
        if (recognition === instance) recognition = null
        const message = error instanceof Error ? error.message : String(error)
        emit({ phase: 'error', message })
        finish(transcript)
      }
    },

    async stopRecording(nextCallbacks?: Partial<SystemSpeechCallbacks>) {
      if (nextCallbacks) {
        callbacks = { ...callbacks, ...nextCallbacks } as SystemSpeechCallbacks
      }
      const instance = recognition
      if (!instance) {
        const text = transcript.trim()
        emit(text ? { phase: 'done', text } : { phase: 'idle' })
        return text
      }
      return await new Promise<string>((resolve) => {
        const timeout = setTimeout(() => {
          const text = transcript.trim()
          emit(text ? { phase: 'done', text } : { phase: 'idle' })
          finish(text)
        }, 1500)
        stopResolver = (text) => {
          clearTimeout(timeout)
          resolve(text)
        }
        try {
          instance.stop()
        } catch {
          const text = transcript.trim()
          emit(text ? { phase: 'done', text } : { phase: 'idle' })
          finish(text)
        }
      })
    },

    cancel() {
      const resolve = stopResolver
      stopResolver = null
      transcript = ''
      const instance = recognition
      recognition = null
      try {
        instance?.abort()
      } catch {}
      emit({ phase: 'idle' })
      resolve?.('')
    },
  }
}

function getSpeechRecognitionCtor(): SystemSpeechRecognitionCtor | null {
  const globalRef = globalThis as typeof globalThis & {
    SpeechRecognition?: SystemSpeechRecognitionCtor
    webkitSpeechRecognition?: SystemSpeechRecognitionCtor
  }
  return globalRef.SpeechRecognition ?? globalRef.webkitSpeechRecognition ?? null
}

function transcriptFromResultEvent(event: any) {
  const results = event?.results
  if (!results) return ''
  const parts: string[] = []
  for (let index = 0; index < results.length; index++) {
    const text = results[index]?.[0]?.transcript
    if (typeof text === 'string' && text.trim()) parts.push(text.trim())
  }
  return parts.join(' ').replace(/\s+/g, ' ').trim()
}
