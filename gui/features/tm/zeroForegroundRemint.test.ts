import { expect, test } from 'bun:test'

import {
  shouldRemintAfterBackground,
  ZERO_FOREGROUND_REMINT_STALE_MS,
} from './zeroForegroundRemintShared'

const STALE = 60_000

test('no background recorded means no re-mint', () => {
  expect(shouldRemintAfterBackground(null, 1_000_000, STALE)).toBe(false)
})

test('a short background stay keeps the client group', () => {
  expect(shouldRemintAfterBackground(1_000_000, 1_000_000 + STALE - 1, STALE)).toBe(false)
})

test('a background at exactly the stale window re-mints', () => {
  expect(shouldRemintAfterBackground(1_000_000, 1_000_000 + STALE, STALE)).toBe(true)
})

test('an overnight background re-mints', () => {
  expect(shouldRemintAfterBackground(1_000_000, 1_000_000 + 8 * 3_600_000, STALE)).toBe(true)
})

test('a clock jump backwards does not re-mint', () => {
  expect(shouldRemintAfterBackground(1_000_000, 999_000, STALE)).toBe(false)
})

test('the default stale window is fifteen minutes', () => {
  expect(ZERO_FOREGROUND_REMINT_STALE_MS).toBe(15 * 60 * 1000)
})
