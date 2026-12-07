import { expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { claudeUsageFromCapture } from './claude'

const fixture = (name: string) => readFileSync(join(import.meta.dir, '../../../tests/fixtures/account-usage', name), 'utf8')
const render = (fiveHour: number, week: number) =>
  JSON.stringify({ rate_limits: { five_hour: { used_percentage: fiveHour, resets_at: 1791421200 }, seven_day: { used_percentage: week, resets_at: 1791846000 } } })

test('status line captures read both windows and the reset that frees the account', () => {
  // the weekly window is tighter (28% left vs 98%), so its reset matters
  expect(claudeUsageFromCapture(fixture('claude-statusline-oss.jsonl'))).toMatchObject({
    status: 'active', availablePrimaryPercent: 98, availableSecondaryPercent: 28,
    primaryResetAtMs: 1_800_000_000_000, secondaryResetAtMs: 1_800_600_000_000, resetAtMs: 1_800_600_000_000,
  })
  expect(claudeUsageFromCapture(fixture('claude-statusline-personal.jsonl'))).toMatchObject({
    status: 'quota_exceeded', availablePrimaryPercent: 100, availableSecondaryPercent: 0, resetAtMs: 1_800_200_000_000,
  })
  // pre-fetch renders name no window
  expect(claudeUsageFromCapture('{"session_id":"abc"}')).toBeUndefined()
  expect(claudeUsageFromCapture('')).toBeUndefined()
  // the newest render wins and a torn trailing line never shadows it
  expect(claudeUsageFromCapture(`${render(3, 9)}\n${render(4, 10)}\n{"rate_limits":`)).toMatchObject({
    availablePrimaryPercent: 96, availableSecondaryPercent: 90, resetAtMs: 1_791_846_000_000,
  })
  // a burst that spends the five hours points at the five-hour reset; ties go to the week
  expect(claudeUsageFromCapture(render(80, 10))?.resetAtMs).toBe(1_791_421_200_000)
  expect(claudeUsageFromCapture(render(50, 50))?.resetAtMs).toBe(1_791_846_000_000)
  expect(claudeUsageFromCapture(render(100, 50))?.status).toBe('rate_limited')
})
