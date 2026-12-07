import {
  otaOutcomeMessage,
  runOtaCheck,
  type RunOtaCheckDeps,
  type RunOtaCheckOutcome,
} from './ota-update-orchestrator'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`OTA_ORCHESTRATOR_FAIL ${message}`)
    process.exit(1)
  }
}

type Counts = { checked: number; applied: number; logged: number }

function deps(c: Counts, over: Partial<RunOtaCheckDeps> = {}): RunOtaCheckDeps {
  return {
    isEnabled: true,
    checkForUpdate: async () => { c.checked++; return { isAvailable: true } },
    logError: () => { c.logged++ },
    ...over,
  }
}
const counts = (): Counts => ({ checked: 0, applied: 0, logged: 0 })
const apply = (c: Counts) => async () => { c.applied++ }

// disabled never touches the network
{
  const c = counts()
  const out = await runOtaCheck(deps(c, { isEnabled: false, applyUpdate: apply(c) }))
  assert(out === 'skipped-disabled' && c.checked === 0 && c.applied === 0, 'disabled does no work')
}

// nothing available never applies
{
  const c = counts()
  const out = await runOtaCheck(deps(c, { checkForUpdate: async () => ({ isAvailable: false }), applyUpdate: apply(c) }))
  assert(out === 'no-update' && c.applied === 0, 'unavailable never applies')
}

// the automatic check only reports availability: no download, no reload
{
  const c = counts()
  const out = await runOtaCheck(deps(c))
  assert(out === 'available' && c.checked === 1, 'automatic check reports available without applying')
}

// an explicit tap applies exactly once
{
  const c = counts()
  const out = await runOtaCheck(deps(c, { applyUpdate: apply(c) }))
  assert(out === 'updating' && c.applied === 1, 'explicit tap applies once')
}

// a throwing check or apply is logged, never thrown on launch
{
  const c = counts()
  const out = await runOtaCheck(deps(c, { checkForUpdate: async () => { throw new Error('network') } }))
  assert(out === 'error' && c.logged === 1, 'thrown check returns error')
  const failedApply = await runOtaCheck(deps(c, { applyUpdate: async () => { throw new Error('download') } }))
  assert(failedApply === 'error' && c.logged === 2, 'thrown apply returns error')
}

{
  const c = counts()
  const out = await runOtaCheck(deps(c, { applyUpdate: async () => 'staged' }))
  assert(out === 'staged' && c.logged === 0, 'a staged download returns its own outcome')
}

// every outcome the Settings button can see has its own status line
{
  const outcomes: RunOtaCheckOutcome[] = ['skipped-disabled', 'no-update', 'available', 'updating', 'staged', 'error']
  const messages = outcomes.map(otaOutcomeMessage)
  assert(messages.every((message) => message.length > 0), 'outcome messages are non-empty')
  assert(new Set(messages).size === outcomes.length, 'each outcome has a distinct message')
}

console.log(`OTA_ORCHESTRATOR_PASS cases=${cases}`)
