import { expect, test } from 'bun:test'
import { decideGovernor, type GovernorCandidate, type GovernorState } from './governor'

const job = (root_pid: number, priority = 0): GovernorCandidate =>
  ({ root_pid, root_age_secs: root_pid, cpu_percent: 50, deadline_bound: false, holds_shared_lock: false, priority })
const state = (under_ms: number, candidates: GovernorCandidate[], extra: Partial<GovernorState> = {}): GovernorState => ({
  observed_at_ms: 1_000_000,
  local_idle_percent: 3,
  cores: 16,
  quiet_held: false,
  quiet_waiting: false,
  builder_only: false,
  paused_count: 0,
  clocks: { sustained_start_ms: 1_000_000 - under_ms, recovery_start_ms: null, last_cleared_ms: null, last_action_ms: null, was_under_floor: true },
  jobs: { paused: [], candidates },
  ...extra,
})
const pids = (actions: { root_pid: number }[]) => actions.map((action) => action.root_pid)

test('jobs next in line are warned before the pause, priority work last', () => {
  expect(decideGovernor(state(30_000, [job(1), job(2)])).decision).toBe('hold')
  const early = decideGovernor(state(90_000, [job(1), job(2, 5)]))
  expect([early.pause, pids(early.warn)]).toEqual([null, [1]])
  const due = decideGovernor(state(200_000, [job(1, 5), job(2), job(3)]))
  expect([due.pause?.root_pid, pids(due.warn)]).toEqual([2, [3]])
})

test('a lone hot job is never paused for pressure', () => {
  const plan = decideGovernor(state(200_000, [job(1)]))
  expect([plan.decision, plan.pause, pids(plan.warn)]).toEqual(['hold', null, []])
})

test('a queued quiet window warns the work it will pause', () => {
  const plan = decideGovernor(state(0, [job(1)], { local_idle_percent: 60, quiet_waiting: true, clocks: { sustained_start_ms: null, recovery_start_ms: null, last_cleared_ms: null, last_action_ms: null, was_under_floor: false } }))
  expect([plan.decision, pids(plan.warn), plan.pause]).toEqual(['apply', [1], null])
})

test('a short dip keeps the stretch, a minute above the floor ends it', () => {
  const dip = decideGovernor(state(120_000, [job(1), job(2)], { local_idle_percent: 25 }))
  const later = (ms: number, local_idle_percent: number) =>
    decideGovernor(state(0, [job(1), job(2)], { observed_at_ms: 1_000_000 + ms, local_idle_percent, clocks: { ...dip.clocks } }))
  expect([dip.pause, later(45_000, 25).clocks.sustained_start_ms, later(60_000, 25).clocks.sustained_start_ms]).toEqual([null, 880_000, null])
  expect(later(60_000, 3).pause?.root_pid).toBe(1)
})
