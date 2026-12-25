import { useSyncExternalStore } from 'react'

export const VOICE_SERVICES = [
  { id: 'gpt-live', label: 'GPT-Live' },
  { id: 'gemini-live', label: 'Gemini Live' },
] as const
export type VoiceService = (typeof VOICE_SERVICES)[number]['id']

export type VoiceMode = {
  sessionId: string
  service: VoiceService
  // working: the agent has a spoken request it has not answered yet
  phase: 'connecting' | 'listening' | 'working'
  speaking: boolean
  muted: boolean
}

// the one spoken conversation, by the chat it is with. VoiceModeHost holds the call
// open for as long as this is set.
let current: VoiceMode | null = null
const listeners = new Set<() => void>()
const read = () => current
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
function write(next: VoiceMode | null) {
  current = next
  listeners.forEach((listener) => listener())
}

export const useVoiceMode = () => useSyncExternalStore(subscribe, read, read)

export function startVoiceMode(sessionId: string, service: VoiceService) {
  if (current?.sessionId === sessionId && current.service === service) return
  write({ sessionId, service, phase: 'connecting', speaking: false, muted: false })
}
// true when this is what stopped it, so only the first reason is shown
export function stopVoiceMode() {
  const on = current !== null
  write(null)
  return on
}
export function updateVoiceMode(change: Partial<Pick<VoiceMode, 'phase' | 'speaking' | 'muted'>>) {
  if (current) write({ ...current, ...change })
}

export function voiceModeLabel({ phase, speaking, muted }: VoiceMode) {
  if (phase === 'connecting') return 'Connecting'
  if (muted) return 'Muted'
  if (speaking) return 'Speaking'
  return phase === 'working' ? 'Working' : 'Listening'
}
