// STT (speech-to-text) engine abstraction. The system recognizer is the default.
// Parakeet Ultra and Phonon-2 run on-device through FluidAudio and download
// only when the user picks them in Speech settings.

import { IS_ANDROID, IS_MACOS, IS_NON_MAC_DESKTOP } from '~/features/tm/platform'

export type OnDeviceSttEngineId = 'parakeet-ultra' | 'phonon-2'
export type SttEngineId = 'system-speech' | OnDeviceSttEngineId

export type SttEngineOption = {
  id: SttEngineId
  label: string
  description: string
  // shown next to on-device models, which download when the user picks them
  sizeLabel?: string
}

export type CustomDictionary = string[]

export const STT_ENGINE_OPTIONS: SttEngineOption[] = [
  {
    id: 'system-speech',
    label: IS_ANDROID ? 'Android' : IS_NON_MAC_DESKTOP ? 'Browser' : 'Apple',
    description: IS_ANDROID
      ? 'Uses Android speech recognition for dictation-style voice input. No download needed.'
      : IS_NON_MAC_DESKTOP
        ? "Uses your browser's speech recognition for dictation-style voice input. No download needed."
        : `Uses Apple Speech on ${IS_MACOS ? 'this Mac' : 'iPhone'} for dictation-style voice input. No download needed.`,
  },
  {
    id: 'parakeet-ultra',
    label: 'Parakeet Ultra',
    sizeLabel: '~630 MB',
    description:
      "Moondream's post-trained Parakeet v3. Runs on this phone, works offline, and understands 25 languages.",
  },
  {
    id: 'phonon-2',
    label: 'Phonon-2',
    sizeLabel: '~360 MB',
    description:
      'Compressed Parakeet v3 retrain that runs fastest on the Neural Engine. English only, needs iOS 18 or later.',
  },
]

export const DEFAULT_STT_ENGINE: SttEngineId = 'system-speech'

export function isOnDeviceSttEngine(id: SttEngineId): id is OnDeviceSttEngineId {
  return id !== 'system-speech'
}

export function normalizeSttEngine(value?: string | null): SttEngineId {
  return value === 'parakeet-ultra' || value === 'phonon-2' || value === 'system-speech'
    ? value
    : DEFAULT_STT_ENGINE
}

export function normalizeCustomDictionary(words?: readonly string[] | null): CustomDictionary {
  const byKey = new Map<string, string>()
  for (const word of words ?? []) {
    const normalized = normalizeDictionaryWord(word)
    if (!normalized) continue
    const key = normalized.toLowerCase()
    if (!byKey.has(key)) {
      byKey.set(key, normalized)
    }
  }
  return [...byKey.values()].sort((a, b) => a.localeCompare(b, undefined, { sensitivity: 'base' }))
}

function normalizeDictionaryWord(word: string): string {
  return word
    .split(/\s+/)
    .join(' ')
    .trim()
}
