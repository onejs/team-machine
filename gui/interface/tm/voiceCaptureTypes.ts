import type { SttEngineId } from './sttTypes'

export type VoiceAudio = Blob

export type VoiceCapture = {
  isAvailable(): boolean
  // resolves once recording has actually started (mic permission granted, stream live).
  start(): Promise<void>
  // stops and returns the captured audio, or null if nothing was captured.
  stop(): Promise<VoiceAudio | null>
  cancel(): void
}

export type VoicePhase =
  | 'idle'
  | 'checking'
  | 'downloading'
  | 'starting'
  | 'recording'
  | 'stopping'

export type UseVoiceTranscriptionOptions = {
  sessionId?: string
  ownerKey?: string
  sttEngine?: SttEngineId
  customDictionary?: readonly string[]
  conformanceTranscript?: string
  // a recorder without its own recognizer hands the audio here
  transcribe?: (audio: VoiceAudio) => Promise<string>
  onFinish?: (transcript: string) => void
  onRecordStart?: () => void
  onTranscript?: (transcript: string) => void
  onError?: (error: string) => void
}

export type VoiceTranscription = {
  phase: VoicePhase
  // false where this device has no microphone to record from
  available: boolean
  progress: number
  isRecording: boolean
  isBusy: boolean
  error: string
  start: () => Promise<void>
  stop: (options?: { waitForTranscript?: boolean }) => Promise<string>
  cancel: () => Promise<void>
  abandon: () => Promise<string>
  reset: () => void
  finish: () => Promise<void>
  getPhase: () => VoicePhase
  promoteSession: (from: string, to: string) => void
}
