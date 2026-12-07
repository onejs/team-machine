import { strict as assert } from 'node:assert'
import { createSystemSpeechEngine } from './systemSpeechEngine'

declare const test: (name: string, fn: () => void | Promise<void>) => void

type SpeechGlobal = typeof globalThis & {
  SpeechRecognition?: unknown
  webkitSpeechRecognition?: unknown
}

type Listener = (event: unknown) => void

function speechGlobal() {
  return globalThis as SpeechGlobal
}

function setSpeechRecognitionCtor(ctor: unknown) {
  const target = speechGlobal()
  target.SpeechRecognition = ctor
  target.webkitSpeechRecognition = ctor
}

class TestSpeechRecognition {
  static last: TestSpeechRecognition | null = null
  lang = ''
  continuous = false
  interimResults = false
  maxAlternatives = 1
  aborted = false
  private listeners = new Map<string, Listener[]>()

  constructor() {
    TestSpeechRecognition.last = this
  }

  addEventListener(name: string, listener: Listener) {
    const listeners = this.listeners.get(name) ?? []
    listeners.push(listener)
    this.listeners.set(name, listeners)
  }

  emit(name: string, event: Record<string, unknown> = {}) {
    for (const listener of this.listeners.get(name) ?? []) {
      listener({ type: name, ...event })
    }
  }

  start() {
    this.emit('start')
  }

  stop() {
    this.emit('end')
  }

  abort() {
    this.aborted = true
    this.emit('end')
  }
}

class SilentSpeechRecognition extends TestSpeechRecognition {
  start() {}
}

test('system speech engine emits transcripts from browser recognition results', async () => {
  const originalSpeechRecognition = speechGlobal().SpeechRecognition
  const originalWebkitSpeechRecognition = speechGlobal().webkitSpeechRecognition
  try {
    setSpeechRecognitionCtor(TestSpeechRecognition)
    const phases: string[] = []
    const transcripts: string[] = []
    const engine = createSystemSpeechEngine({ startTimeoutMs: 50 })

    await engine.startRecording({
      onStateChange: (state) => phases.push(state.phase),
      onTranscript: (text) => transcripts.push(text),
    })

    TestSpeechRecognition.last?.emit('result', {
      resultIndex: 0,
      results: [
        Object.assign([{ transcript: ' hello coordinator ', confidence: 0.9 }], {
          isFinal: true,
        }),
      ],
    })
    TestSpeechRecognition.last?.emit('end')

    assert.deepEqual(phases, ['requesting-permission', 'recording', 'done'])
    assert.deepEqual(transcripts, ['hello coordinator'])
  } finally {
    setSpeechRecognitionCtor(originalSpeechRecognition)
    speechGlobal().webkitSpeechRecognition = originalWebkitSpeechRecognition
  }
})

test('system speech engine aborts when browser recognition never starts', async () => {
  const originalSpeechRecognition = speechGlobal().SpeechRecognition
  const originalWebkitSpeechRecognition = speechGlobal().webkitSpeechRecognition
  try {
    setSpeechRecognitionCtor(SilentSpeechRecognition)
    const errors: string[] = []
    const engine = createSystemSpeechEngine({ startTimeoutMs: 5 })

    await engine.startRecording({
      onStateChange: (state) => {
        if (state.phase === 'error') errors.push(state.message)
      },
    })
    await new Promise((resolve) => setTimeout(resolve, 20))

    assert.equal(TestSpeechRecognition.last?.aborted, true)
    assert.deepEqual(errors, [
      'System speech recognition did not start. Check microphone permission.',
    ])
  } finally {
    setSpeechRecognitionCtor(originalSpeechRecognition)
    speechGlobal().webkitSpeechRecognition = originalWebkitSpeechRecognition
  }
})

test('system speech engine resolves stop when cancel races stopRecording', async () => {
  const originalSpeechRecognition = speechGlobal().SpeechRecognition
  const originalWebkitSpeechRecognition = speechGlobal().webkitSpeechRecognition
  try {
    setSpeechRecognitionCtor(TestSpeechRecognition)
    const phases: string[] = []
    const engine = createSystemSpeechEngine({ startTimeoutMs: 50 })

    await engine.startRecording({
      onStateChange: (state) => phases.push(state.phase),
    })
    const stop = engine.stopRecording()
    engine.cancel()

    assert.equal(await stop, '')
    assert(phases.includes('idle'))
  } finally {
    setSpeechRecognitionCtor(originalSpeechRecognition)
    speechGlobal().webkitSpeechRecognition = originalWebkitSpeechRecognition
  }
})
