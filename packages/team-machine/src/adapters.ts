import type { HarnessMaintenance, HarnessScript, StandingScript } from './contracts.js'

/** a provider adapter: install, sign in, credentials, usage for one CLI */
export function defineHarness(harness: HarnessScript): HarnessScript
export function defineHarness(harness: HarnessMaintenance): HarnessMaintenance
export function defineHarness(harness: HarnessMaintenance): HarnessMaintenance {
  return harness
}

/**
 * The `run` of an `always` schedule that reacts to each session's events with
 * that session's context (state, transcript since a cursor, model calls, quota, one write).
 */
export function sidecar<S extends object = Record<string, unknown>>(
  definition: import('./sidecar.js').SidecarDefinition<S>,
): StandingScript {
  return async (input) => (await import('./sidecar.js')).runSidecar(definition, input)
}
