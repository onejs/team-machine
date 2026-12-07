import { envValue } from './env'
import { getConformanceScenario } from './conformanceScenario'
import { frozenDemo } from './frozenDemo'
import { DEMO_FIXTURE } from './storeConfig'

// A frozen "now" for deterministic captures/tests. When TM_FIXED_NOW (epoch
// ms) is set, every render-affecting relative-time + recency calculation reads it
// instead of the wall clock — so before/after screenshots of the same frozen serve
// snapshot stay byte-stable even when captured hours apart (only the clock would
// otherwise drift the "2m"/"1d" labels).
// Unset (the normal app) → live Date.now().
let cached: number | null | undefined
function fixedNow(): number | null {
  if (cached === undefined) {
    const raw = envValue('VITE_TM_FIXED_NOW') || envValue('TM_FIXED_NOW')
    const n = raw ? Number(raw) : Number.NaN
    cached = Number.isFinite(n) && n > 0 ? n : null
  }
  return cached
}

export function nowMs(): number {
  if (frozenDemo) return frozenDemo.nowMs
  const scenario = getConformanceScenario()
  if (scenario) return scenario.nowMs
  if (DEMO_FIXTURE) return DEMO_FIXTURE.now()
  return fixedNow() ?? Date.now()
}
