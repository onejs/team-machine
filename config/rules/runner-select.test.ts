import { expect, test } from 'bun:test'
import { decideRunnerSelect, type RunnerCandidate } from './runner-select'

const candidate = (runner: string, pace: RunnerCandidate['pace'], extra: Partial<RunnerCandidate> = {}): RunnerCandidate =>
  ({ runner, fallback: false, provider: runner, pace, prefer: 1, refusal: null, ...extra })
const decide = (candidates: RunnerCandidate[], person = false) =>
  decideRunnerSelect({ operation: 'runner_select', likeliest: true, person, candidates })
const odds = (candidates: RunnerCandidate[]) => {
  const decision = decide(candidates)
  return 'odds' in decision ? Object.fromEntries(decision.odds) : {}
}

test('the pool with quota to spare takes the launch: md at 2026-12-23 19:55Z', () => {
  const md = [
    candidate('sonnet', 0.1),
    candidate('codex-astra-medium', 48.2),
    candidate('muse-wonder-1.0', 'paused', { refusal: 'account paused' }),
    candidate('helium', 3.7),
  ]
  const share = odds(md)
  expect(share.sonnet).toBeGreaterThanOrEqual(95)
  expect(share.helium).toBeLessThan(5)
  expect(share['muse-wonder-1.0']).toBeUndefined()
  // prefer scales a share; it never removes a member
  expect(odds([candidate('a', 1), candidate('b', null, { prefer: 0.5 })]).b).toBeCloseTo(100 / 3)
  // an untouched pool is capped rather than infinite
  expect(odds([candidate('untouched', 0), candidate('unmeasured', null)]).unmeasured).toBeCloseTo(100 / 11)
})

test('usable accounts before paused ones, preferred runners before the fallback group', () => {
  const pausedOnly = candidate('sonnet', 'paused', { refusal: 'account paused', paused_refusal: null })
  const fallback = candidate('codex', 1, { fallback: true, paused_refusal: null })
  expect(decide([pausedOnly, fallback], true)).toMatchObject({ runner: 'codex', fallback: true, paused: false })
  expect(decide([pausedOnly, { ...fallback, refusal: 'spent', paused_refusal: 'spent' }], true)).toMatchObject({ runner: 'sonnet', paused: true })
  expect(decide([pausedOnly])).toEqual({ runner: null })
})
