import type {
  ApiAgent,
  ApiAgentCatalog,
  ApiRunner,
  ApiRunnerOptionValue,
  ApiSpeechConfig,
  ApiLaunchSpec,
} from './api'
import {
  resolvedRunnerOptionValues,
  runnerOptionChoices,
  runnerOptionOverridesWithChange,
  runnerOptionValuesCompatible,
} from './runnerOptions'
export {
  resolvedRunnerOptionValues,
  runnerOptionChoices,
  runnerOptionOverridesWithChange,
  runnerOptionValuesCompatible,
} from './runnerOptions'
import {
  DEFAULT_STT_ENGINE,
  normalizeCustomDictionary,
  type SttEngineId,
} from '~/interface/tm/sttTypes'
import {
  EFFORT_LEVELS,
  effortDisplayLabel,
  effortLevelsUpTo,
  type EffortId,
} from './effort'
export { effortDisplayLabel, type EffortId } from './effort'

export type AgentSpawnIntent = Pick<
  ApiLaunchSpec,
  'agent' | 'permissions' | 'runner' | 'options' | 'account'
> & { runner: string }

export type TeamMachineSpeechConfig = ApiSpeechConfig

export const DEFAULT_SPEECH_CONFIG: TeamMachineSpeechConfig = {
  stt_engine: DEFAULT_STT_ENGINE,
  custom_dictionary: [],
}

export function speechConfigWithSttEngine(
  previous: TeamMachineSpeechConfig,
  sttEngine: SttEngineId,
): TeamMachineSpeechConfig {
  return { ...previous, stt_engine: sttEngine }
}

export function speechConfigWithCustomDictionary(
  previous: TeamMachineSpeechConfig,
  words: readonly string[],
): TeamMachineSpeechConfig {
  return { ...previous, custom_dictionary: normalizeCustomDictionary(words) }
}

export function createSessionAgents(catalog: ApiAgentCatalog): ApiAgent[] {
  return catalog.agents.filter((agent) => agent.presentation.create_session)
}

export function runnersForAgent(catalog: ApiAgentCatalog, agent: ApiAgent | undefined): ApiRunner[] {
  if (!agent) return []
  const byId = new Map(catalog.runners.runners.map((runner) => [runner.id, runner]))
  return agent.runners.flatMap((id) => {
    const runner = byId.get(id)
    return runner ? [runner] : []
  })
}

export function defaultRunnerForAgent(
  catalog: ApiAgentCatalog,
  agent: ApiAgent | undefined,
): ApiRunner | undefined {
  if (!agent?.default_runner) return undefined
  return runnersForAgent(catalog, agent).find((runner) => runner.id === agent.default_runner)
}

export function spawnIntent(
  agent: ApiAgent | undefined,
  runner: ApiRunner | undefined,
  optionOverrides: Readonly<Record<string, ApiRunnerOptionValue>>,
  account: string | undefined,
): AgentSpawnIntent | undefined {
  if (
    !agent ||
    !runner?.available ||
    !runnerOptionValuesCompatible(
      runner,
      resolvedRunnerOptionValues(runner, optionOverrides, agent.option_defaults),
    )
  ) return undefined
  return {
    agent: agent.id,
    runner: runner.id,
    ...(Object.keys(optionOverrides).length ? { options: { ...optionOverrides } } : null),
    ...(account ? { account } : null),
  }
}

export function spawnIntentForSession(session: {
  agent?: string | null
  permissions?: string | null
  runner?: string | null
  runner_options?: Readonly<Record<string, ApiRunnerOptionValue>> | null
  launch_account?: { name?: string | null } | null
}): AgentSpawnIntent | undefined {
  const runner = session.runner ?? undefined
  if (!runner || runner !== runner.trim() || runner.includes(':')) {
    return undefined
  }
  // sessions launched without --agent record no agent binding; fall back to
  // their permission set, mirroring the sibling "same agent" relaunch.
  const agent = session.agent ?? undefined
  const permissions = session.permissions ?? undefined
  const binding = qualifiedCatalogId(agent)
    ? { agent }
    : permissions && permissions === permissions.trim()
      ? { permissions }
      : undefined
  if (!binding) return undefined
  const account = session.launch_account?.name ?? undefined
  const options = session.runner_options ?? {}
  return {
    ...binding,
    runner,
    ...(Object.keys(options).length ? { options: { ...options } } : null),
    ...(account ? { account } : null),
  }
}

function qualifiedCatalogId(value: string | undefined): value is string {
  if (!value) return false
  const [scope, id, extra] = value.split(':')
  return (
    (scope === 'global' || scope === 'project') &&
    !!id &&
    id === id.trim() &&
    value === value.trim() &&
    extra === undefined
  )
}

// The full reasoning-effort ladder, lowest → highest. Codex's 5.6 family adds
// `max` on top of the 5.5-era `xhigh` cap, and Claude also tops out at `max`.
// Every consumer truncates this ladder to what the model actually supports, so
// never show an effort step the model rejects.
//
// `ultra` stays in the vocabulary but is no model's ceiling. The codex CLI
// accepts it, yet it is not a reasoning tier: measured on codex 0.153.3 against
// a capturing provider, `ultra` and `max` both send
// `reasoning: {"effort":"max","context":"all_turns"}`, and the server's own
// effort enum is none/minimal/low/medium/high/xhigh/max with no `ultra` in it
// (a bogus value is rejected with exactly that list). What `ultra` really
// changes is a `<multi_agent_mode>` developer message that turns codex's
// internal sub-agent delegation ON, where `max` and `xhigh` turn it OFF. Those
// helpers are invisible to Team Machine, which this repo forbids. It is not
// model-specific either (gpt-5.5 accepts it too). So it remains renderable
// for a live session that reports it, and nothing offers it.
const CLAUDE_EFFORT_OPTIONS = effortLevelsUpTo('max')

// Codex model catalog — the single source of truth for every codex model's
// display label and reasoning-effort ceiling (`maxEffort`). Entries are
// recognition-only: they exist so a running session renders a truthful label and
// a truthful number of effort steps, never to offer a model for a new spawn
// (the runner catalog owns that now). Order matters for dated legacy runtime
// variants because prefix matching returns the first entry whose id is a prefix.
const CODEX_MODEL_CATALOG = [
  { id: 'gpt-6.2-astra', label: 'Astra', maxEffort: 'max' },
  { id: 'gpt-6.2-sol', label: 'Sol', maxEffort: 'max' },
  { id: 'gpt-6-astra', label: 'Astra', maxEffort: 'max' },
  { id: 'gpt-6.1-terra', label: 'Terra', maxEffort: 'max' },
  { id: 'gpt-6-luna', label: 'Luna', maxEffort: 'xhigh' },
  { id: 'gpt-5.6-sol', label: 'Sol', maxEffort: 'max' },
  { id: 'gpt-5.6-luna', label: 'Luna', maxEffort: 'max' },
  { id: 'gpt-5.5', label: 'GPT 5.5', maxEffort: 'xhigh' },
  { id: 'gpt-5.4-mini', label: 'GPT 5.4 mini', maxEffort: 'xhigh' },
  { id: 'gpt-5.4', label: 'GPT 5.4', maxEffort: 'xhigh' },
  { id: 'gpt-5.2', label: 'GPT 5.2', maxEffort: 'xhigh' },
] as const satisfies readonly { id: string; label: string; maxEffort: EffortId }[]

// Resolve a live/short codex model id to its catalog entry. Accepts the exact
// slug (`gpt-5.6-sol`) or a longer runtime string that starts with it, so a
// session reporting a dated variant still maps to the right effort ceiling.
function codexModelEntry(model?: string | null) {
  const id = model?.trim().toLowerCase()
  if (!id) return undefined
  return (
    CODEX_MODEL_CATALOG.find((entry) => id === entry.id)
    ?? CODEX_MODEL_CATALOG.find((entry) => id.startsWith(entry.id))
  )
}

// Map a model id to a short display label. Accepts BOTH the short launch aliases
// (opus, sonnet, gpt-5.5) and the full runtime model string a live session
// reports (claude-fable-5, claude-opus-4-8, gpt-5.5). Falls back to the raw id so
// an unknown/new model shows its real name instead of a stale default — the
// model chip must reflect what the session is actually running.
export function modelDisplayLabel(model: string): string {
  const m = model.trim()
  if (!m) return 'Default'
  const lower = m.toLowerCase()
  if (lower.includes('fable')) return 'Fable'
  if (lower.includes('opus')) return 'Opus'
  if (lower.includes('sonnet')) return 'Sonnet'
  if (lower.includes('haiku')) return 'Haiku'
  if (lower === 'deepseek-v4' || lower === 'deepseek v4') return 'DeepSeek V4'
  if (lower.includes('flash')) return 'Flash'
  if (lower.includes('gemini')) {
    if (lower.includes('pro')) return 'Pro'
    // a codename reads as itself, like the gpt rule below: gemini-4-carbon is
    // "Carbon", not "Gemini".
    const codename = lower.match(/^gemini-[\d.]+-([a-z]+)$/)?.[1]
    if (codename) return codename.charAt(0).toUpperCase() + codename.slice(1)
    return 'Gemini'
  }
  // grok-4.7 reads as "Grok"; without this the pill shows the raw
  // slug, which is the only place in the app a model id leaks into the UI.
  if (lower.includes('grok')) return 'Grok'
  // muse sessions read as the model name, not the provider: spark is
  // "Spark", wonder and wonder-full share "Wonder". without this the raw
  // slug leaks through and every muse session reads as "M".
  if (lower.includes('wonder')) return 'Wonder'
  if (lower.includes('spark')) return 'Spark'
  // Known codex models get their catalog label ("Sol") so the UI reads the
  // model name, not the implementation slug ("gpt-5.6-sol").
  const codex = codexModelEntry(m)
  if (codex) return codex.label
  // An uncatalogued codex codename still reads as its name: `gpt-6-astra` is
  // "Astra", so its chip is "A". Without this every unknown GPT collapsed to
  // the family prefix ("GPT 6-astra" → "G"), which is what a brand-new model
  // looked like until someone remembered to catalogue it. Only a trailing
  // alphabetic codename counts, so `gpt-5.5` keeps "GPT 5.5"; `mini`/`nano`
  // are size tiers rather than names.
  const codename = lower.match(/^gpt-[\d.]+-(?!mini$|nano$)([a-z]+)$/)?.[1]
  if (codename) return codename.charAt(0).toUpperCase() + codename.slice(1)
  if (lower.startsWith('gpt')) return m.replace(/^gpt[-\s]*/i, 'GPT ')
  return m
}

// The full model identity for surfaces that read as TEXT rather than a chip —
// the desktop stage header and composer ("Fable 5", "Opus 4.8", "Sol", "Gemini 3.7 Flash").
// modelDisplayLabel drops the version because a compact chip has no room for it;
// a header line does, and the version is what tells two Opus runs apart.
export function modelFullLabel(model: string): string {
  const label = modelDisplayLabel(model)
  const claudeVersion = model
    .trim()
    .toLowerCase()
    .replace(/^claude-/, '')
    .match(/^(?:fable|opus|sonnet|haiku)-(\d+(?:-\d+)?)$/)?.[1]
  if (claudeVersion) return `${label} ${claudeVersion.replace('-', '.')}`
  const geminiVersion = model
    .trim()
    .toLowerCase()
    .match(/^gemini-(\d+(?:\.\d+)?)-(?:flash|pro)/)?.[1]
  if (geminiVersion) return `Gemini ${geminiVersion} ${label}`
  return label
}

// use the configured display label for known models and derive an initial for unknown models.
export function modelChipLabel(model: string): string {
  return modelDisplayLabel(model).match(/[a-z0-9]/i)?.[0]?.toUpperCase() ?? 'M'
}

// The effort steps a session's harness AND its active model actually offer — the
// chip's pie draws one slice per step and fills up to the active one. Codex
// efforts depend on the model (the 5.6 family reaches `max`, 5.5/5.4 stop at
// `xhigh`), so the caller passes the live model; Claude's set is
// model-independent. An unknown codex model starts at the universally supported
// `xhigh` floor. A higher effort reported by the live session extends that scale
// because the session record is stronger evidence than the recognition catalog.
export function effortOptionsForHarness(
  harness: string | undefined,
  model?: string | null,
  activeEffort?: string | null,
  configuredLabel?: string | null,
  schemaEfforts?: readonly { id: string; label: string }[],
) {
  let options: { id: string; label: string }[]
  // A runner that declares its own effort enum has already answered this, and
  // its answer covers harnesses this switch has never heard of. Claude and
  // Codex keep their model-dependent ladders because their ceiling moves with
  // the model, which no single runner schema can express.
  if (schemaEfforts?.length && harness !== 'claude' && harness !== 'codex') {
    options = schemaEfforts.map((option) => ({ ...option }))
  } else {
    switch (harness) {
      case 'claude':
        options = CLAUDE_EFFORT_OPTIONS
        break
      case 'codex':
        options = effortLevelsUpTo(codexModelEntry(model)?.maxEffort ?? 'xhigh')
        break
      case 'grok':
      case 'agy':
      case 'gemini':
        options = effortLevelsUpTo('xhigh')
        break
      case 'muse':
      case 'muse-spark':
      case 'meta':
        // Muse sessions report max in the wild; without a ladder the chip
        // draws no pie and reads as an empty letter.
        options = effortLevelsUpTo('max')
        break
      default:
        options = schemaEfforts?.length ? schemaEfforts.map((option) => ({ ...option })) : []
    }
  }
  const active = activeEffort?.trim().toLowerCase()
  if (!active || options.some((option) => option.id === active)) return options
  const knownIndex = EFFORT_LEVELS.indexOf(active as EffortId)
  if (knownIndex >= 0) return effortLevelsUpTo(EFFORT_LEVELS[knownIndex])
  return [...options, { id: active, label: effortDisplayLabel(active, configuredLabel)! }]
}

// ── create-sheet launch axes ────────────────────────────────────────────────
// The sheet presents provider → model → effort, plus accounts, smart mode, and a
// role. Those axes are the design; their values come from the configured catalog
// (features/tm/catalogProfiles.ts), never from tables in this file.

import type { AgentLaunchTargetOption, AgentSpawnKind } from './types'
import { launchAccounts, launchEfforts, launchGroups, launchModels, launchProviders } from './catalogProfiles'

export function modelOptionsForAgent(catalog: ApiAgentCatalog, agent: AgentSpawnKind) {
  return launchModels(catalog, agent)
}

export function effortOptionsForAgent(
  catalog: ApiAgentCatalog,
  agent: AgentSpawnKind,
  model?: string | null,
) {
  return launchEfforts(catalog, agent, model ?? undefined)
}

// launch targets are the routing parents: provider, account, and configured
// group. runner recipes stay behind the provider's model/effort controls so
// implementation names never leak into the picker as sibling agents.
export function launchTargetOptions(
  catalog: ApiAgentCatalog,
): AgentLaunchTargetOption[] {
  const targets: AgentLaunchTargetOption[] = []
  for (const provider of launchProviders(catalog)) {
    const activeAccount = catalog.runners.runners.find(
      (runner) => runner.presentation.provider === provider.id && runner.active_account,
    )?.active_account
    const defaultAccount = catalog.runners.runners.find(
      (runner) => runner.presentation.provider === provider.id && runner.default_account,
    )?.default_account
    const preferredAccount = activeAccount ?? defaultAccount
    targets.push({
      id: `agent:${provider.id}`,
      kind: 'agent',
      agent: provider.id,
      label: provider.label,
      detail: 'Smart routing',
    })
    for (const account of launchAccounts(catalog, provider.id)) {
      targets.push({
        id: `account:${provider.id}:${account}`,
        kind: 'account',
        agent: provider.id,
        label: `${provider.label} ${account}`,
        detail: account,
        account,
        preferred: account === preferredAccount,
      })
    }
  }
  for (const group of launchGroups(catalog)) {
    targets.push({
      id: `group:${group.id}`,
      kind: 'group',
      agent: group.id,
      label: group.label,
      detail: 'Size group',
    })
  }
  return targets
}

export function smartRoutingLaunchTargets(
  targets: AgentLaunchTargetOption[],
): AgentLaunchTargetOption[] {
  const out: AgentLaunchTargetOption[] = []
  const collapsed = new Set<string>()
  for (const target of targets) {
    if (target.kind !== 'account') {
      out.push(target)
      if (target.kind === 'agent') collapsed.add(target.agent)
      continue
    }
    if (collapsed.has(target.agent)) continue
    collapsed.add(target.agent)
    out.push({
      id: `agent:${target.agent}`,
      kind: 'agent',
      agent: target.agent,
      label: target.label.split(' ')[0] ?? target.label,
      detail: 'Smart routing',
    })
  }
  return out
}

// fold a per-account target id onto the collapsed provider id it belongs to, so the
// selected row stays highlighted when Smart Routing is toggled on.
export function smartRoutingTargetId(id: string): string {
  const [kind, agent] = id.split(':')
  return kind === 'account' && agent ? `agent:${agent}` : id
}

// which account to pin when Smart Routing is turned OFF for a provider.
export function preferredAccountTarget(
  targets: AgentLaunchTargetOption[],
  agent: AgentSpawnKind,
): AgentLaunchTargetOption | undefined {
  const accounts = targets.filter((target) => target.kind === 'account' && target.agent === agent)
  return accounts.find((target) => target.preferred) ?? accounts[0]
}

export function hasAccountLaunchTargets(targets: AgentLaunchTargetOption[]): boolean {
  return targets.some((target) => target.kind === 'account')
}

// Default slug for a swipe-added child session: the parent slug plus the
// smallest free number starting at 2 (`river-deneb-2`, `-3`, …). The daemon
// pins slugs, so the child must not reuse the parent's bare slug.
export function nextChildSlug(
  parentSlug: string,
  existingSlugs: ReadonlySet<string> | readonly string[],
): string {
  const taken =
    existingSlugs instanceof Set ? existingSlugs : new Set(existingSlugs)
  const base = parentSlug.trim() || 'session'
  for (let n = 2; ; n++) {
    const candidate = `${base}-${n}`
    if (!taken.has(candidate)) return candidate
  }
}
