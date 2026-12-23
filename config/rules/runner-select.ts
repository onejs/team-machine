import { defineRule } from 'team-machine'
// runner_select: which compiled candidate a group launch runs. Rust compiles
// every candidate of the preferred runners and the fallback group and reports
// why each one cannot take the launch; this draws among the rest.
// specs/model-selection.md holds the contract and a worked example.

export type RunnerCandidate = {
  runner: string
  /** from the fallback group rather than the preferred runners */
  fallback: boolean
  provider: string
  /**
   * F of the candidate's account pool: when its capacity returns over when it
   * runs dry, so below 1 it outlasts its reset. null when nothing measures it.
   */
  pace: number | 'spent' | 'paused' | null
  /** the model's `prefer`, 1 unless its catalog entry sets one */
  prefer: number
  /** why it cannot take the launch with usable accounts, or null */
  refusal: string | null
  /** person launches only: why it cannot take the launch even on a paused account */
  paused_refusal?: string | null
}

export type RunnerSelectRequest = {
  operation: 'runner_select'
  /** pick the likeliest member instead of drawing (catalog answers) */
  likeliest: boolean
  person: boolean
  candidates: RunnerCandidate[]
}

export type RunnerSelectDecision =
  | { runner: null }
  | { runner: string; fallback: boolean; paused: boolean; odds_percent: number; odds: [string, number][] }

/** The most an under-used pool can outweigh one on pace; reached at F = 0.1. */
const MAX_SPARE = 10

/** How much quota the pool can spare before it resets: 1 on pace or unmeasured. */
export function spare(pace: RunnerCandidate['pace']): number {
  if (pace === null) return 1
  if (typeof pace !== 'number') return 0
  return pace > 0 ? Math.min(MAX_SPARE, 1 / pace) : MAX_SPARE
}

/** P(member) = prefer × spare over its sum; by prefer alone when no pool has any spare. */
export function selectionOdds(members: RunnerCandidate[]): [string, number][] {
  const weigh = (weight: (member: RunnerCandidate) => number) => {
    const total = members.reduce((sum, member) => sum + weight(member), 0)
    return total > 0 ? members.map((member): [string, number] => [member.runner, weight(member) / total]) : undefined
  }
  return weigh((member) => member.prefer * spare(member.pace)) ?? weigh((member) => member.prefer) ?? []
}

/** The member `roll` (0 to 1) lands on, or the likeliest one (the first listed wins a tie). */
function pick(odds: [string, number][], roll: number | 'likeliest'): [string, number] | undefined {
  const drawable = odds.filter(([, p]) => p > 0)
  if (roll === 'likeliest') return drawable.reduce((best, member) => (best && member[1] <= best[1] ? best : member), drawable[0])
  let cumulative = 0
  // rounding can leave the roll above the summed odds
  return drawable.find(([, p]) => roll < (cumulative += p)) ?? drawable.at(-1)
}

/**
 * Usable accounts before paused ones, and the preferred runners before the
 * fallback group; within one stage, one draw.
 */
export function decideRunnerSelect(request: RunnerSelectRequest, roll = Math.random()): RunnerSelectDecision {
  const stages: [boolean, boolean][] = [[false, false], [true, false]]
  if (request.person) stages.push([false, true], [true, true])
  for (const [fallback, paused] of stages) {
    const odds = selectionOdds(request.candidates.filter((candidate) =>
      candidate.fallback === fallback && (paused ? candidate.paused_refusal === null : candidate.refusal === null)))
    const picked = pick(odds, request.likeliest ? 'likeliest' : roll)
    if (!picked) continue
    return {
      runner: picked[0],
      fallback,
      paused,
      odds_percent: picked[1] * 100,
      odds: odds.map(([runner, p]): [string, number] => [runner, p * 100]),
    }
  }
  return { runner: null }
}

export default defineRule<'runner-select'>((_ctx, request) => decideRunnerSelect(request as RunnerSelectRequest))
