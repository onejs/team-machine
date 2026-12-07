import { expect, test } from 'bun:test'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { codexUsageFromProbe, type CodexProbe } from './codex'

const fixture = (name: string): CodexProbe =>
  JSON.parse(readFileSync(join(import.meta.dir, '../../../tests/fixtures/account-usage', name), 'utf8'))

const revoked = 'failed to fetch codex rate limits: GET https://chatgpt.com/backend-api/wham/usage failed: 401 Unauthorized; body={"error":{"code":"token_revoked"},"status":401}'

test('auth failures read as signed out, other probe errors as unanswered', () => {
  for (const [field, message, status] of [
    ['rate_limits', revoked, 'signed_out'],
    ['rate_limits', 'upstream timeout', 'unknown'],
    ['account', 'workspace routing discovery unauthorized (401)', 'signed_out'],
    ['account', 'connection reset', 'unknown'],
  ] as const) {
    const probe: CodexProbe = {
      account: { result: { account: { type: 'chatgpt' } } },
      rate_limits: { result: { rateLimits: {} } },
      [field]: { error: { message } },
    }
    expect(codexUsageFromProbe(probe)).toEqual({ status, lastError: message, source: 'codex_app_server' })
  }
  expect(codexUsageFromProbe({ account: { result: { account: null } }, rate_limits: {} }).status).toBe('signed_out')
})

test('a single weekly window is also the weekly reading; two windows stay separate', () => {
  const weekly = codexUsageFromProbe(fixture('codex-personal.json'))
  expect(weekly).toMatchObject({
    status: 'active', availablePrimaryPercent: 89, availableSecondaryPercent: 89,
    secondaryResetAtMs: 1_800_000_000_000, secondaryWindowMs: 604_800_000,
  })
  const two = codexUsageFromProbe({
    account: { result: { account: { type: 'chatgpt' } } },
    rate_limits: { result: { rateLimits: {
      primary: { usedPercent: 6, resetsAt: 1782619333 },
      secondary: { usedPercent: 34, resetsAt: 1783188300 },
      rateLimitReachedType: null,
    } } },
  })
  expect(two).toMatchObject({ availablePrimaryPercent: 94, availableSecondaryPercent: 66, secondaryResetAtMs: 1_783_188_300_000 })
})

test('credits and ordinary usage come only from what the provider reports', () => {
  const work = fixture('codex-work.json')
  const limits = work.rate_limits.result.rateLimits
  const result = work.rate_limits.result
  expect(codexUsageFromProbe(work)).toMatchObject({ availablePrimaryPercent: 0, creditsBalance: undefined, availableUsageResets: undefined })
  limits.credits = { hasCredits: true, unlimited: false, balance: '100' }
  result.rateLimitResetCredits = { availableCount: 0 }
  expect(codexUsageFromProbe(work)).toMatchObject({ status: 'active', creditsBalance: 100, availableUsageResets: 0 })

  limits.primary.usedPercent = 0
  limits.rateLimitReachedType = null
  result.ordinaryUsageAllowed = true
  expect(codexUsageFromProbe(work).subscriptionUsageAllowed).toBe(true)
  for (const [key, value] of [['spendControlReached', true], ['individualLimit', { usedPercent: 100 }], ['rateLimitReachedType', 'rate_limit_reached']] as const) {
    expect(codexUsageFromProbe({ ...work, rate_limits: { result: { ...result, rateLimits: { ...limits, [key]: value } } } })
      .subscriptionUsageAllowed).toBe(false)
  }
  delete result.ordinaryUsageAllowed
  expect(codexUsageFromProbe(work).subscriptionUsageAllowed).toBeUndefined()
})
