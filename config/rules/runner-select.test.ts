import { expect, test } from 'bun:test'
import { decideRunnerSelect, type RunnerCandidate } from './runner-select'

const candidate = (runner: string, tier: number, headroom: number, extra: Partial<RunnerCandidate> = {}): RunnerCandidate =>
  ({ runner, fallback: false, tier, provider: runner, headroom, refusal: null, ...extra })
const odds = (candidates: RunnerCandidate[], keep = 0.8) => {
  const decision = decideRunnerSelect({ operation: 'runner_select', keep, fallback_keep: 1, likeliest: true, person: false, candidates })
  return 'odds' in decision ? decision.odds.map(([runner, p]) => `${runner} ${p.toFixed(1)}`) : []
}

test('odds follow pool pace across tiers (specs/model-selection.md)', () => {
  // a pool burning three times too fast has headroom 1/3; unmeasured pools have 1
  const sonnet = candidate('sonnet', 0, 1 / 3)
  expect(odds([sonnet, candidate('contrib', 0, 1), candidate('open', 1, 1)])).toEqual(['sonnet 20.0', 'contrib 60.0', 'open 20.0'])
  expect(odds([sonnet, candidate('open', 1, 1)])).toEqual(['sonnet 26.7', 'open 73.3'])
})

test('usable accounts before paused ones, preferred tiers before the fallback group', () => {
  const pick = (candidates: RunnerCandidate[], person = true) =>
    decideRunnerSelect({ operation: 'runner_select', keep: 1, fallback_keep: 1, likeliest: true, person, candidates })
  const pausedOnly = candidate('sonnet', 0, 1, { refusal: 'account paused', paused_refusal: null })
  const fallback = candidate('codex', 0, 1, { fallback: true, paused_refusal: null })
  expect(pick([pausedOnly, fallback])).toMatchObject({ runner: 'codex', fallback: true, paused: false })
  expect(pick([pausedOnly, { ...fallback, refusal: 'spent', paused_refusal: 'spent' }])).toMatchObject({ runner: 'sonnet', paused: true })
  expect(pick([pausedOnly], false)).toEqual({ runner: null })
})
