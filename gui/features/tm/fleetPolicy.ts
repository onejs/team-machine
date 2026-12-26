export type PolicyKind = 'standing' | 'temporary'

export type PolicyDraft = {
  id: string
  topic: string
  kind: PolicyKind
  text: string
  replaces?: string
  removed?: boolean
}

export type PolicyUpdate = PolicyDraft & {
  created_at_ms: number
  author: string
}

export type Automation = {
  title: string
  description: string
  model_runs: string
  enabled: boolean
  every?: string | null
  cron?: string | null
  machines?: string[] | null
  always: boolean
}

export type TreeSetting = { enabled: boolean } | { effort: string; offered: boolean } | { starts_at: string } | { new_chat: true }

export type ModelListing = {
  provider: string
  label: string
  enabled: boolean
  efforts?: { id: string; label: string; offered: boolean }[]
  starts_at?: string
  new_chat?: boolean
}

type Retirement = { path: string; entry: string; retired_at_ms: number }

export type ProviderSetupRow = {
  id: string
  label: string
  installed: boolean
  version?: string | null
  signed_in?: boolean | null
  can_install?: boolean
}

export type MachineLocalStatus = {
  latest_release?: string
  checks: { name: string; status: 'ok' | 'warn' | 'unavailable'; detail: string }[]
  storage: {
    retired_count: number
    recovery_count: number
    recent_retired: Retirement[]
    recent_recoveries: Retirement[]
  } | null
  providers?: ProviderSetupRow[]
  recent_folders?: string[]
}

export type PolicySummary = {
  standing: PolicyUpdate[]
  temporary: PolicyUpdate[]
  recent: PolicyUpdate[]
}

const RECENT_POLICY_LIMIT = 50

// mirrors `src/fleet_policies.rs::active_updates` + `summary()`: newest first,
// standing replaces by lowercase topic or id, temporary replaces by id.
export function applyPolicyDraft(
  current: PolicySummary,
  draft: PolicyDraft,
  createdAtMs: number,
  author = 'you',
): PolicySummary {
  const topic = draft.topic.trim()
  const text = draft.text.trim()
  if (!topic || (!draft.removed && !text)) return current
  if (current.recent.some((entry) => entry.id === draft.id)) return current
  const update: PolicyUpdate = {
    ...draft,
    topic,
    text,
    created_at_ms: createdAtMs,
    author,
  }
  const topicLower = topic.toLowerCase()
  const matchesReplaced = (entry: PolicyUpdate) =>
    (draft.replaces !== undefined && entry.id === draft.replaces) || entry.id === draft.id

  const standing = draft.kind === 'standing'
    ? [
        ...(draft.removed ? [] : [update]),
        ...current.standing.filter(
          (entry) => entry.topic.trim().toLowerCase() !== topicLower && !matchesReplaced(entry),
        ),
      ]
    : current.standing

  const temporary = draft.kind === 'temporary'
    ? [
        ...(draft.removed ? [] : [update]),
        ...current.temporary.filter((entry) => !matchesReplaced(entry)),
      ]
    : current.temporary

  return {
    standing,
    temporary,
    recent: [update, ...current.recent].slice(0, RECENT_POLICY_LIMIT),
  }
}

type PendingFleetPolicy = {
  readonly machineId: string
  readonly draft: PolicyDraft
  readonly createdAtMs: number
  readonly confirmedAtMs?: number
}

let pendingPolicies: readonly PendingFleetPolicy[] = []
const pendingPolicyListeners = new Set<() => void>()

function emitPendingPolicies(next: readonly PendingFleetPolicy[]) {
  pendingPolicies = next
  for (const listener of pendingPolicyListeners) listener()
}

export function subscribePendingFleetPolicies(listener: () => void) {
  pendingPolicyListeners.add(listener)
  return () => {
    pendingPolicyListeners.delete(listener)
  }
}

export function readPendingFleetPolicies() {
  return pendingPolicies
}

export function beginPendingFleetPolicy(machineId: string, draft: PolicyDraft, createdAtMs: number) {
  emitPendingPolicies([
    ...pendingPolicies.filter((entry) => entry.draft.id !== draft.id),
    { machineId, draft, createdAtMs },
  ])
}

export function acknowledgePendingFleetPolicy(draftId: string, confirmedAtMs: number) {
  if (!pendingPolicies.some((entry) => entry.draft.id === draftId)) return
  emitPendingPolicies(
    pendingPolicies.map((entry) =>
      entry.draft.id === draftId ? { ...entry, confirmedAtMs } : entry,
    ),
  )
}

export function dropPendingFleetPolicy(draftId: string) {
  if (!pendingPolicies.some((entry) => entry.draft.id === draftId)) return
  emitPendingPolicies(pendingPolicies.filter((entry) => entry.draft.id !== draftId))
}

export function reconcilePendingFleetPolicies(machineId: string | undefined, summary: PolicySummary | null) {
  if (!machineId || !summary || pendingPolicies.length === 0) return
  const next = pendingPolicies.filter((entry) => entry.machineId !== machineId || !policyReachedProjection(entry, summary))
  if (next.length !== pendingPolicies.length) emitPendingPolicies(next)
}

function policyReachedProjection(entry: PendingFleetPolicy, summary: PolicySummary) {
  if (summary.recent.some((update) => update.id === entry.draft.id)) return true
  const oldest = summary.recent.at(-1)
  return entry.confirmedAtMs !== undefined && summary.recent.length >= RECENT_POLICY_LIMIT
    && !!oldest && oldest.created_at_ms > entry.confirmedAtMs
}

export function withPendingFleetPolicies(
  machineId: string | undefined,
  summary: PolicySummary | null,
  pending: readonly PendingFleetPolicy[],
): PolicySummary | null {
  if (!machineId || !summary || pending.length === 0) return summary
  let next = summary
  for (const entry of pending) {
    if (entry.machineId !== machineId || policyReachedProjection(entry, summary)) continue
    next = applyPolicyDraft(next, entry.draft, entry.createdAtMs)
  }
  return next
}

export type FleetConfiguration = {
  release?: string | null
  access?: import('./access/levels').AccessState
  machine_pool?: string
  machine_pools?: string[]
  automations?: Record<string, Automation>
  models?: Record<string, ModelListing>
  local_status?: MachineLocalStatus
  pending_device_approval?: {
    direct: boolean
    request_id: string
    key_fingerprint: string
    expires_at_ms: number
    verification: 'system' | 'pin' | null
  }
  policies: PolicySummary | null
  scheduled_commands: {
    id: string
    every_secs: number
    cron?: string
    in_scope: boolean
    recipient: string
  }[] | null
  context: {
    state: string
    desired: string | null
    applied: string | null
    selected_sets: string[]
    paths: string[]
  } | null
}
