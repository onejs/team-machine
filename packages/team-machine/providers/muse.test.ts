import { expect, test } from 'bun:test'
import { museUsageFromObservation } from './muse'

const now = 1_789_771_153_179
// the block a live probe returned for a work account on 2026-09-18
const observed = {
  window: { usedPercent: 7, windowDurationMins: 300, resetsAtMs: 1_789_783_989_000 },
  weekly: { usedPercent: 2, resetsAtMs: 1_789_948_800_000 },
}

test('the short window is primary and the week secondary, clamped', () => {
  expect(museUsageFromObservation({ usage: observed }, now)).toMatchObject({
    status: 'active', availablePrimaryPercent: 93, availableSecondaryPercent: 98,
    primaryResetAtMs: 1_789_783_989_000, secondaryResetAtMs: 1_789_948_800_000, resetAtMs: 1_789_783_989_000,
  })
  const over = { window: { ...observed.window, usedPercent: 130 }, weekly: { ...observed.weekly, usedPercent: 100 } }
  expect(museUsageFromObservation({ usage: over }, now)).toMatchObject({
    status: 'quota_exceeded', availablePrimaryPercent: 0, availableSecondaryPercent: 0, resetAtMs: 1_789_948_800_000,
  })
  expect(() => museUsageFromObservation({ usage: { weekly: observed.weekly } }, now)).toThrow('no window')
})

test('a refused turn spends the window its reset names', () => {
  const soon = now + 3_600_000
  expect(museUsageFromObservation({ quotaResetsAtMs: soon }, now)).toEqual({
    status: 'quota_exceeded', availablePrimaryPercent: 0, primaryResetAtMs: soon, resetAtMs: soon, source: 'muse_subscription',
  })
  const later = now + 3 * 86_400_000
  expect(museUsageFromObservation({ quotaResetsAtMs: later }, now)).toMatchObject({ availableSecondaryPercent: 0, secondaryResetAtMs: later })
})
