import { strict as assert } from 'node:assert'
import {
  DEFAULT_STT_ENGINE,
  normalizeCustomDictionary,
  normalizeSttEngine,
} from './sttTypes'

declare const test: (name: string, fn: () => void) => void

test('normalizes custom dictionary entries', () => {
  const normalized = normalizeCustomDictionary([' Tamagui ', 'tamagui', 'Soot   Sim', '', 'GPUI'])
  assert.deepEqual(normalized, ['GPUI', 'Soot Sim', 'Tamagui'])
})

test('defaults STT to Apple speech and drops retired engines', () => {
  assert.equal(DEFAULT_STT_ENGINE, 'system-speech')
  assert.equal(normalizeSttEngine(undefined), 'system-speech')
  assert.equal(normalizeSttEngine('whisper'), 'system-speech')
  assert.equal(normalizeSttEngine('parakeet-api'), 'system-speech')
  assert.equal(normalizeSttEngine('parakeet-ultra'), 'parakeet-ultra')
  assert.equal(normalizeSttEngine('phonon-2'), 'phonon-2')
})
