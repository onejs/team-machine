import { defineRule } from 'team-machine'
// runner_select: which compiled candidate a group launch runs. Rust compiles
// every candidate of the preferred tiers and the fallback group and reports why
// each one cannot take the launch; this picks among the rest. specs/model-selection.md
// holds the contract and worked examples.

export type RunnerCandidate = {
  runner: string
  /** from the fallback group rather than the preferred tiers */
  fallback: boolean
  /** 0-based preference tier within its group */
  tier: number
  provider: string
  /** pool headroom of the candidate's provider */
  headroom: number
  /** why it cannot take the launch with usable accounts, or null */
  refusal: string | null
  /** person launches only: why it cannot take the launch even on a paused account */
  paused_refusal?: string | null
}

export type RunnerSelectRequest = {
  operation: 'runner_select'
  keep: number
  fallback_keep: number
  /** pick the likeliest member instead of drawing (catalog answers) */
  likeliest: boolean
  person: boolean
  candidates: RunnerCandidate[]
}

export type RunnerSelectDecision =
  | { runner: null }
  | { runner: string; fallback: boolean; paused: boolean; tier: number; odds_percent: number; odds: [string, number][] }

type Member = { runner: string; headroom: number }
type TierOdds = { stop: number; members: [string, number][] }

/**
 * P(member) = Π(1 − stop of earlier tiers) × stop(tier) × h / Σh, where a tier
 * ends the walk with keep × min(1, h_tier / h_rest) and the last tier always does.
 */
export function selectionOdds(tiers: Member[][], keep: number): TierOdds[] {
  const top = (members: Member[]) => members.reduce((max, member) => Math.max(max, member.headroom), 0)
  let reach = 1
  return tiers.map((tier, index) => {
    let stop = 1
    if (index + 1 < tiers.length) {
      const rest = tiers.slice(index + 1).reduce((max, later) => Math.max(max, top(later)), 0)
      stop = keep * (rest <= 0 ? 1 : Math.min(1, top(tier) / rest))
    }
    const total = tier.reduce((sum, member) => sum + member.headroom, 0)
    const members = tier.map((member): [string, number] =>
      [member.runner, reach * stop * (total > 0 ? member.headroom / total : 1 / tier.length)])
    reach *= 1 - stop
    return { stop, members }
  })
}

/** The member `roll` (0 to 1) lands on, or the likeliest one (an earlier tier wins a tie). */
export function pick(odds: TierOdds[], roll: number | 'likeliest'): { tier: number; runner: string; p: number } | undefined {
  let cumulative = 0
  let found: { tier: number; runner: string; p: number } | undefined
  for (const [index, tier] of odds.entries()) {
    for (const [runner, p] of tier.members) {
      if (p <= 0) continue
      if (roll === 'likeliest') {
        if (!found || p > found.p) found = { tier: index + 1, runner, p }
        continue
      }
      cumulative += p
      found = { tier: index + 1, runner, p }
      if (roll < cumulative) return found
    }
  }
  // rounding can leave the roll above the summed odds
  return found
}

/**
 * Usable accounts before paused ones, and the preferred tiers before the
 * fallback group; within one stage, the tier walk by pool pace.
 */
export function decideRunnerSelect(request: RunnerSelectRequest, roll = Math.random()): RunnerSelectDecision {
  const stages: [boolean, boolean][] = [[false, false], [true, false]]
  if (request.person) stages.push([false, true], [true, true])
  for (const [fallback, paused] of stages) {
    const eligible = request.candidates.filter((candidate) =>
      candidate.fallback === fallback && (paused ? candidate.paused_refusal === null : candidate.refusal === null))
    if (!eligible.length) continue
    const tiers = [...new Set(eligible.map((candidate) => candidate.tier))].sort((a, b) => a - b)
      .map((tier) => eligible.filter((candidate) => candidate.tier === tier))
    const odds = selectionOdds(tiers, fallback ? request.fallback_keep : request.keep)
    const picked = pick(odds, request.likeliest ? 'likeliest' : roll)
    if (!picked) continue
    return {
      runner: picked.runner,
      fallback,
      paused,
      tier: picked.tier,
      odds_percent: picked.p * 100,
      odds: odds.flatMap((tier) => tier.members.map(([runner, p]): [string, number] => [runner, p * 100])),
    }
  }
  return { runner: null }
}

export default defineRule<'runner-select'>((_ctx, request) => decideRunnerSelect(request as RunnerSelectRequest))
