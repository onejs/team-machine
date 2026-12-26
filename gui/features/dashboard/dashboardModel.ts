import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import agyMark from '~/assets/providers/agy.png?url'
import claudeMark from '~/assets/providers/claude.png?url'
import codexMark from '~/assets/providers/codex.png?url'
import grokMark from '~/assets/providers/grok.png?url'
import museMark from '~/assets/providers/muse.png?url'
import opencodeMark from '~/assets/providers/opencode.png?url'
import type { ApiAccountStatusSnapshot, ApiAccountsResponse } from '~/features/tm/api'
import { activeCloudBootstrapMachineID, cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import { machineAccounts } from '~/features/tm/data/machine/queries'
import { useFixtureRows } from '~/features/tm/conformanceScenarioContext'
import { frozenDemo } from '~/features/tm/frozenDemo'
import { useTeamMachineCommands, useTeamMachineMachineRowsSelector } from '~/features/tm/store'
import { pullHttpPullTransports, useQuery, zero } from '~/features/tm/zeroClient'
import { zeroClientAvailable } from '~/features/tm/zeroClientGate'
import { formatByteCount, formatStatusDuration, type OverviewMachine } from '~/interface/tm/overviewModel'
import { clockTime, MONTHS, SHORT_WEEKDAYS } from '~/interface/tm/textUtils'
import { useStableCallback } from '~/interface/tm/useStableCallback'
import type { MachineAccountRow, MachineConfigCatalogRow, MachineRow } from '~/features/tm/zeroSchema'

// each provider's logo, keyed by account provider.
export const PROVIDER_MARKS: Record<string, string> = {
  claude: claudeMark,
  codex: codexMark,
  agy: agyMark,
  grok: grokMark,
  muse: museMark,
  opencode: opencodeMark,
}

// the Fleet page's figures, shared by the native page (mobile/next/Fleet.native.tsx)
// and the web and macOS page (FleetTab.tsx).
export const percent = (value: number | null | undefined) => (value == null ? 'Unavailable' : `${Math.round(value)}%`)
export const bytes = (value: number | null | undefined) => formatByteCount(value) || 'Unavailable'

export function machineSessionCountLabel(machine: Pick<OverviewMachine, 'online' | 'agentCount' | 'activeCount'>): string {
  if (!machine.online) return 'Offline'
  const total = machine.agentCount
  const active = machine.activeCount ?? 0
  if (total === 0) return '0 sessions'
  if (active === 0) return `${total} idle`
  if (active === total) return `${active} active`
  return `${active} of ${total} active`
}

export function summary(machine: OverviewMachine) {
  if (!machine.online) return 'Offline'
  const parts = [
    machine.memoryAvailableBytes == null ? null : `${formatByteCount(machine.memoryAvailableBytes)} mem free`,
    machine.diskFreeBytes == null ? null : `${formatByteCount(machine.diskFreeBytes)} disk free`,
    machine.batteryPercent == null ? null : `${machine.batteryPercent}% battery`,
    machineSessionCountLabel(machine),
  ]
  return parts.filter(Boolean).join(', ')
}

// the workload figures a machine row carries beyond its tile: load against its
// cores, the kernel's memory pressure and the heavy jobs it is running and queueing.
export function machineWorkload(row: MachineRow | undefined, now: number, includeHomeDisk = true) {
  if (!row) return []
  const rows: [string, string][] = []
  if (row.load_1m != null) rows.push(['Load', row.cores ? `${row.load_1m.toFixed(1)} on ${row.cores} cores` : row.load_1m.toFixed(1)])
  if (row.memory_pressure) rows.push(['Memory pressure', row.memory_pressure.charAt(0).toUpperCase() + row.memory_pressure.slice(1)])
  if (row.gpu_busy_percent != null) rows.push(['GPU', `${Math.round(row.gpu_busy_percent)}% busy`])
  if (row.windows) {
    const { heavy_held, heavy_waiting, heavy_slots, quiet } = row.windows
    rows.push(['Heavy jobs', `${heavy_held}${heavy_slots ? ` of ${heavy_slots}` : ''} running${heavy_waiting ? `, ${heavy_waiting} waiting` : ''}`])
    if (quiet) rows.push(['Quiet window', 'Held'])
  }
  if (includeHomeDisk && row.home_disk_free_bytes != null) rows.push(['Home disk free', bytes(row.home_disk_free_bytes)])
  if (row.sampled_at_ms) {
    const age = formatStatusDuration(row.sampled_at_ms, now)
    rows.push(['Sampled', age === 'now' ? 'Just now' : `${age} ago`])
  }
  return rows
}

export type Account = ApiAccountStatusSnapshot & { active: boolean }
export type ProviderAccounts = { provider: string; accounts: Account[] }

export const ADDABLE_PROVIDERS = ['claude', 'codex', 'agy', 'muse', 'grok'] as const

const PROVIDER_TITLES: Record<string, string> = { claude: 'Claude', codex: 'Codex', agy: 'Gemini', muse: 'Muse', grok: 'Grok' }
export const providerTitle = (provider: string) => PROVIDER_TITLES[provider] ?? provider.charAt(0).toUpperCase() + provider.slice(1)

export function accountKey(provider: string, account: string) {
  return `${provider} ${account}`
}

export function normalizeAgentId(raw: string): string {
  const trimmed = raw.trim()
  const bare = trimmed.includes(':') ? trimmed.slice(trimmed.lastIndexOf(':') + 1).trim() : trimmed
  return bare.toLowerCase()
}

export type DashboardAgentOption = {
  id: string
  label: string
  description?: string | null
}

export function dashboardAgentOptions(catalogRows: readonly MachineConfigCatalogRow[]): DashboardAgentOption[] {
  const seen = new Map<string, DashboardAgentOption>()
  for (const row of catalogRows) {
    for (const agent of row.agent_catalog?.agents ?? []) {
      const id = normalizeAgentId(agent.name || agent.id)
      if (!id || seen.has(id)) continue
      const label = agent.presentation?.label?.trim() || id.charAt(0).toUpperCase() + id.slice(1)
      seen.set(id, { id, label, description: agent.description })
    }
  }
  return [...seen.values()]
}

export function accountAgentOptions(
  catalogAgents: readonly DashboardAgentOption[],
  disabledAgents: readonly string[],
): DashboardAgentOption[] {
  const result = [...catalogAgents]
  const seen = new Set(result.map((agent) => agent.id))
  for (const raw of disabledAgents) {
    const id = normalizeAgentId(raw)
    if (!id || seen.has(id)) continue
    seen.add(id)
    result.push({ id, label: id.charAt(0).toUpperCase() + id.slice(1) })
  }
  return result
}

export function disabledAgentsSummary(
  disabledAgents: readonly string[],
  agents: readonly DashboardAgentOption[],
): string | undefined {
  const names = disabledAgentNames(disabledAgents, agents)
  return names && `Disabled for ${names}`
}

// the agents an account is off for, named when there are two or fewer.
export function disabledAgentNames(
  disabledAgents: readonly string[],
  agents: readonly DashboardAgentOption[],
): string | undefined {
  if (disabledAgents.length === 0) return undefined
  if (disabledAgents.length > 2) return `${disabledAgents.length} agents`
  const labelById = new Map(agents.map((agent) => [agent.id, agent.label]))
  return disabledAgents.map((id) => labelById.get(normalizeAgentId(id)) ?? id).join(', ')
}

export const accountNeedsSignIn = (account: Account, machines: readonly AccountMachineStatus[]) =>
  account.status === 'signed_out' || machines.some((machine) => machine.state === 'signed_out')

export type AccountMachineState = 'works' | 'signed_out' | 'missing' | 'unknown'
export type AccountMachineStatus = {
  machineId: string
  label: string
  online: boolean
  state: AccountMachineState
}

export function accountMachineStatuses(
  rows: readonly MachineAccountRow[],
  machines: readonly OverviewMachine[],
  provider: string,
  account: string,
): AccountMachineStatus[] {
  const rowByMachine = new Map(rows.map((row) => [row.machine_id, row]))
  return machines.map((machine) => {
    const row = rowByMachine.get(machine.machineId)
    if (!row) return { machineId: machine.machineId, label: machine.label, online: machine.online, state: 'unknown' }
    const found = (row.providers ?? [])
      .find((entry) => entry.provider === provider)
      ?.accounts.find((entry) => entry.account === account)
    if (!found) return { machineId: machine.machineId, label: machine.label, online: machine.online, state: 'missing' }
    const signedOut = found.status === 'signed_out' || found.signed_in === false
    return {
      machineId: machine.machineId,
      label: machine.label,
      online: machine.online,
      state: signedOut ? 'signed_out' : 'works',
    }
  })
}

export type HarnessVersionRow = {
  name: string
  installed: boolean
  version?: string | null
}

export function machineHarnessVersions(
  rows: readonly MachineAccountRow[],
  machineId: string,
): HarnessVersionRow[] {
  const versions = rows.find((row) => row.machine_id === machineId)?.harness_versions
  if (!versions) return []
  return Object.entries(versions)
    .map(([name, info]) => ({
      name,
      installed: info.installed,
      version: info.version,
    }))
    .sort((a, b) => a.name.localeCompare(b.name))
}

// mirrors ApiAccountStatusId; `low` is still usable, just under the routing reserve.
export const STATUS: Record<string, { label: string; color: 'green' | 'yellow' | 'orange' | 'red' | 'gray'; usable: boolean }> = {
  active: { label: 'Available', color: 'green', usable: true },
  low: { label: 'Low', color: 'yellow', usable: true },
  credits: { label: 'On credits', color: 'orange', usable: true },
  rate_limited: { label: 'Rate limited', color: 'orange', usable: false },
  quota_exceeded: { label: 'Out of quota', color: 'red', usable: false },
  paused: { label: 'Paused', color: 'gray', usable: false },
  signed_out: { label: 'Signed out here', color: 'red', usable: false },
  unknown: { label: 'Not checked yet', color: 'gray', usable: false },
}

export function accountGroups(response: ApiAccountsResponse | undefined): ProviderAccounts[] {
  return (response?.providers ?? [])
    .filter((provider) => provider.accounts.length > 0)
    .map((provider) => ({
      provider: provider.provider,
      accounts: provider.accounts.map((account) => ({ ...account, active: account.account === provider.active_account })),
    }))
}

export function accountLabel(account: Pick<Account, 'provider' | 'account'>) {
  return `${providerTitle(account.provider)} ${account.account}`
}

export type AccountView = {
  account: Account
  key: string
  label: string
  paused: boolean
  status: (typeof STATUS)[string]
  quota: ReturnType<typeof usage>
}

export type AccountGroupView = { provider: string; views: AccountView[] }

// every platform lists the same accounts, grouped by provider; a paused account
// stays in its group. a pending toggle counts before Zero confirms it.
export function accountViews(accounts: readonly Account[], requested: ReadonlyMap<string, boolean> = new Map()) {
  const groups: AccountGroupView[] = []
  for (const account of accounts) {
    const key = accountKey(account.provider, account.account)
    const paused = requested.get(key) ?? account.status === 'paused'
    const status = STATUS[paused ? 'paused' : account.status] ?? STATUS.unknown
    const view = { account, key, label: accountLabel(account), paused, status, quota: usage(account) }
    const group = groups.find((item) => item.provider === account.provider)
    if (group) group.views.push(view)
    else groups.push({ provider: account.provider, views: [view] })
  }
  return groups
}

export type UsageWindow = { left: number; resetAt: number | null | undefined }

// the weekly window leads; the short window rides along quietly. a provider
// that reports only one window shows that one as the main figure.
export function usage(account: Account) {
  const primary = account.available_primary_percent
  const secondary = account.available_secondary_percent
  const legacyReset = primary == null || secondary == null ? account.reset_at_ms : undefined
  const week: UsageWindow | undefined = secondary == null
    ? undefined
    : { left: secondary, resetAt: account.secondary_reset_at_ms ?? legacyReset }
  const hour: UsageWindow | undefined = primary == null
    ? undefined
    : { left: primary, resetAt: account.primary_reset_at_ms ?? legacyReset }
  const main = week ?? hour
  if (!main) return undefined
  return { ...main, label: week ? 'week' : '5h', hour: week ? hour : undefined }
}

// the exact reset in the phone's own time zone: the time alone today, with the
// weekday inside the coming week, else the date.
export function resetClock(resetAt: number, now: number) {
  const at = new Date(resetAt)
  const today = new Date(now)
  const time = clockTime(resetAt)
  if (at.getFullYear() === today.getFullYear() && at.getMonth() === today.getMonth() && at.getDate() === today.getDate()) {
    return time
  }
  if (resetAt - now < 6 * 86_400_000) return `${SHORT_WEEKDAYS[at.getDay()]} ${time}`
  return `${MONTHS[at.getMonth()]} ${at.getDate()}, ${time}`
}

export function usageLine(label: string, { left, resetAt }: UsageWindow, now: number) {
  const reset = resetAt && resetAt > now ? `, resets ${resetClock(resetAt, now)}` : ''
  return `${Math.round(left)}% left this ${label}${reset}`
}

export function hourLine({ left, resetAt }: UsageWindow, now: number) {
  const reset = resetAt && resetAt > now ? `, resets ${resetClock(resetAt, now)}` : ''
  return `5h ${Math.round(left)}% left${reset}`
}

// compact clock for cramped tiles: "4p" / "6:20p" inside 18h, "Sat 12p" within
// the week, else "Dec 13". full times stay in the detail view.
export function compactResetClock(resetAt: number, now: number) {
  const at = new Date(resetAt)
  const hours = at.getHours()
  const minutes = at.getMinutes()
  const h12 = hours % 12 || 12
  const meridiem = hours < 12 ? 'a' : 'p'
  const diff = resetAt - now
  if (diff < 18 * 3_600_000) {
    const mm = minutes === 0 ? '' : `:${minutes < 10 ? `0${minutes}` : minutes}`
    return `${h12}${mm}${meridiem}`
  }
  if (diff < 6 * 86_400_000) return `${SHORT_WEEKDAYS[at.getDay()]} ${h12}${meridiem}`
  return `${MONTHS[at.getMonth()]} ${at.getDate()}`
}

export function tileResetClock(window: UsageWindow, now: number) {
  return window.resetAt && window.resetAt > now ? compactResetClock(window.resetAt, now) : undefined
}

// omit the short window's reset clock when it matches the weekly reset (e.g.
// when weekly quota is exhausted), so the tile never repeats the same time.
export function tileHourResetClock(quota: NonNullable<ReturnType<typeof usage>>, now: number) {
  if (!quota.hour) return undefined
  const hourClock = tileResetClock(quota.hour, now)
  if (!hourClock) return undefined
  return hourClock === tileResetClock(quota, now) ? undefined : hourClock
}

export const loadTint = (load: number) => (load >= 85 ? 'red' : load >= 60 ? 'orange' : 'green')

const selectSelfMachineId = (rows: readonly MachineRow[]) =>
  rows.find((machine) => machine.role === 'self')?.machine_id

// accounts arrive through Zero (the daemon's `machine_account` row), so every
// view shares one live copy, a cold start paints the cached one, and nothing
// polls. a re-probe asks the daemon, which publishes the new row.
export function useAccounts(enabled = true) {
  const { refreshAccountUsage } = useTeamMachineCommands()
  const [queryRows, result] = useQuery(machineAccounts, undefined, { enabled })
  const fixtureRows = useFixtureRows()
  const rows = fixtureRows?.machineAccounts ?? queryRows
  // preserve the last loaded snapshot across <Activity mode="hidden"> tab switches
  // so returning to Dashboard never clears accounts or flips syncing back to true.
  const [retainedRows, setRetainedRows] = useState(rows)
  const liveRowsReady = rows.length > 0 || result.type === 'complete'
  if (liveRowsReady && rows !== retainedRows) {
    setRetainedRows(rows)
  }
  const effectiveRows = liveRowsReady ? rows : retainedRows
  const selfMachineId = useTeamMachineMachineRowsSelector(selectSelfMachineId)
  const machineId =
    cloudConnectionMode() === 'edge'
      ? activeCloudBootstrapMachineID()
      : selfMachineId
  const row = effectiveRows.find((candidate) => candidate.machine_id === machineId)
  const [error, setError] = useState<string>()
  // accounts whose usage is being re-probed, by `provider account`.
  const [refreshing, setRefreshing] = useState<ReadonlySet<string>>(new Set())
  const refreshAccount = useCallback(
    (provider: string, account: string) => {
      const key = `${provider} ${account}`
      setRefreshing((current) => new Set(current).add(key))
      return refreshAccountUsage({ provider, account }).then(
        () => setError(undefined),
        (failure: unknown) => setError(failure instanceof Error ? failure.message : String(failure)),
      ).finally(() =>
        setRefreshing((current) => {
          const next = new Set(current)
          next.delete(key)
          return next
        }),
      )
    },
    [refreshAccountUsage],
  )
  // a frozen demo has no Zero; it carries the accounts it captured.
  const providers = frozenDemo ? frozenDemo.accounts?.providers : row?.providers
  const queryError = result.type === 'error' ? result.error.message : undefined
  const groups = useMemo(() => accountGroups(providers ? { providers } : undefined), [providers])
  const loaded =
    Boolean(frozenDemo) ||
    row !== undefined ||
    (result.type === 'complete' && (machineId !== undefined || effectiveRows.length === 0))
  // the first sync after launch is still arriving; fixtures and a frozen demo never sync.
  const syncing = !fixtureRows && !frozenDemo && enabled && !loaded
  const loadError = error ?? queryError
  const reload = useCallback(async () => {
    if (!zeroClientAvailable()) return
    try {
      await zero.connection.connect()
      await pullHttpPullTransports()
      setError(undefined)
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure))
    }
  }, [])
  return useMemo(() => ({
    groups,
    rows: effectiveRows,
    machineId,
    loaded,
    syncing,
    error: loadError,
    reload,
    refreshing,
    refreshAccount,
  }), [effectiveRows, groups, loadError, loaded, machineId, refreshAccount, refreshing, reload, syncing])
}

type AccountOverride<T> = { value: T; token: number; settled: boolean }

const OVERRIDE_FALLBACK_MS = 15_000

function sameAgentList(left: readonly string[] | undefined, right: readonly string[]) {
  const normalizedLeft = [...new Set((left ?? []).map(normalizeAgentId))].sort()
  if (normalizedLeft.length !== right.length) return false
  return normalizedLeft.every((agent, index) => agent === right[index])
}

// hold optimistic account toggle state until Zero confirms the change on the
// displayed machine (or the write fails there), so a toggle never snaps back
// while Zero is still replicating the updated machine_account row.
function useAccountPolicyOverrides(
  accounts: readonly Account[],
  primaryMachineId: string | undefined,
) {
  const [pauseState, setPauseState] = useState<ReadonlyMap<string, AccountOverride<boolean>>>(new Map())
  const [agentState, setAgentState] = useState<ReadonlyMap<string, AccountOverride<readonly string[]>>>(new Map())
  const seqRef = useRef(0)
  const timersRef = useRef(new Map<string, ReturnType<typeof setTimeout>>())

  const clearTimer = useCallback((timerKey: string) => {
    const existing = timersRef.current.get(timerKey)
    if (existing !== undefined) {
      clearTimeout(existing)
      timersRef.current.delete(timerKey)
    }
  }, [])

  useEffect(() => () => {
    for (const timer of timersRef.current.values()) clearTimeout(timer)
    timersRef.current.clear()
  }, [])

  useEffect(() => {
    if (pauseState.size === 0 && agentState.size === 0) return
    const byKey = new Map(accounts.map((account) => [accountKey(account.provider, account.account), account]))

    if (pauseState.size > 0) {
      let changed = false
      const next = new Map(pauseState)
      for (const [key, entry] of pauseState) {
        if (!entry.settled) continue
        const account = byKey.get(key)
        if (account && (account.status === 'paused') === entry.value) {
          next.delete(key)
          clearTimer(`pause:${key}`)
          changed = true
        }
      }
      if (changed) setPauseState(next)
    }

    if (agentState.size > 0) {
      let changed = false
      const next = new Map(agentState)
      for (const [key, entry] of agentState) {
        if (!entry.settled) continue
        const account = byKey.get(key)
        if (account && sameAgentList(account.disabled_agents, entry.value)) {
          next.delete(key)
          clearTimer(`agents:${key}`)
          changed = true
        }
      }
      if (changed) setAgentState(next)
    }
  }, [accounts, agentState, clearTimer, pauseState])

  const beginPause = useCallback((key: string, value: boolean) => {
    const token = ++seqRef.current
    clearTimer(`pause:${key}`)
    setPauseState((current) => new Map(current).set(key, { value, token, settled: false }))
    return token
  }, [clearTimer])

  const finishPause = useCallback((
    key: string,
    token: number,
    missedMachineIds: readonly string[],
    onlineCount: number,
  ) => {
    const failedPrimary =
      onlineCount === 0 ||
      missedMachineIds.length >= onlineCount ||
      (primaryMachineId !== undefined && missedMachineIds.includes(primaryMachineId))
    if (failedPrimary) {
      clearTimer(`pause:${key}`)
      setPauseState((current) => {
        if (current.get(key)?.token !== token) return current
        const next = new Map(current)
        next.delete(key)
        return next
      })
      return
    }
    setPauseState((current) => {
      const entry = current.get(key)
      if (!entry || entry.token !== token) return current
      return new Map(current).set(key, { ...entry, settled: true })
    })
    clearTimer(`pause:${key}`)
    timersRef.current.set(`pause:${key}`, setTimeout(() => {
      timersRef.current.delete(`pause:${key}`)
      setPauseState((current) => {
        if (current.get(key)?.token !== token) return current
        const next = new Map(current)
        next.delete(key)
        return next
      })
    }, OVERRIDE_FALLBACK_MS))
  }, [clearTimer, primaryMachineId])

  const beginDisabledAgents = useCallback((key: string, value: readonly string[]) => {
    const token = ++seqRef.current
    clearTimer(`agents:${key}`)
    setAgentState((current) => new Map(current).set(key, { value, token, settled: false }))
    return token
  }, [clearTimer])

  const finishDisabledAgents = useCallback((
    key: string,
    token: number,
    missedMachineIds: readonly string[],
    onlineCount: number,
  ) => {
    const failedPrimary =
      onlineCount === 0 ||
      missedMachineIds.length >= onlineCount ||
      (primaryMachineId !== undefined && missedMachineIds.includes(primaryMachineId))
    if (failedPrimary) {
      clearTimer(`agents:${key}`)
      setAgentState((current) => {
        if (current.get(key)?.token !== token) return current
        const next = new Map(current)
        next.delete(key)
        return next
      })
      return
    }
    setAgentState((current) => {
      const entry = current.get(key)
      if (!entry || entry.token !== token) return current
      return new Map(current).set(key, { ...entry, settled: true })
    })
    clearTimer(`agents:${key}`)
    timersRef.current.set(`agents:${key}`, setTimeout(() => {
      timersRef.current.delete(`agents:${key}`)
      setAgentState((current) => {
        if (current.get(key)?.token !== token) return current
        const next = new Map(current)
        next.delete(key)
        return next
      })
    }, OVERRIDE_FALLBACK_MS))
  }, [clearTimer, primaryMachineId])

  const requested = useMemo(() => {
    const map = new Map<string, boolean>()
    for (const [key, entry] of pauseState) map.set(key, entry.value)
    return map as ReadonlyMap<string, boolean>
  }, [pauseState])

  const requestedAgents = useMemo(() => {
    const map = new Map<string, readonly string[]>()
    for (const [key, entry] of agentState) map.set(key, entry.value)
    return map as ReadonlyMap<string, readonly string[]>
  }, [agentState])

  return {
    requested,
    requestedAgents,
    beginPause,
    finishPause,
    beginDisabledAgents,
    finishDisabledAgents,
  }
}

// what an account toggle did across the online machines: no misses and no
// error means every machine applied it.
export type AccountPolicyOutcome = {
  account: Account
  action: 'pause' | 'resume' | 'agents'
  missed: readonly { label: string; reason: string }[]
  targets: number
  error?: string
}

// a toggle that failed anywhere, as a title and one line per machine.
export function accountPolicyFailure({ account, action, missed, targets, error }: AccountPolicyOutcome) {
  const name = accountLabel(account)
  const title = action === 'agents' ? `Couldn't update ${name} agent access` : `Couldn't ${action} ${name}`
  if (error) return { title, detail: error }
  if (missed.length === 0) return undefined
  const scope = action === 'agents' ? '' : ` on ${missed.length === targets ? 'any machine' : `${missed.length} of ${targets} machines`}`
  return { title: `${title}${scope}`, detail: missed.map(({ label, reason }) => `${label}: ${reason}`).join('\n') }
}

// pause or resume an account, or change its agent access, on every online
// machine, holding the toggle until Zero confirms it on the displayed machine.
export function useAccountPolicyActions(
  accounts: readonly Account[],
  primaryMachineId: string | undefined,
  machines: readonly OverviewMachine[],
  report: (outcome: AccountPolicyOutcome) => void,
) {
  const { setAccountPaused, setAccountDisabledAgents } = useTeamMachineCommands()
  const online = useMemo(() => machines.filter((machine) => machine.online), [machines])
  const overrides = useAccountPolicyOverrides(accounts, primaryMachineId)
  const { requested, requestedAgents } = overrides
  const disabledFor = useCallback(
    (account: Account) =>
      requestedAgents.get(accountKey(account.provider, account.account)) ?? account.disabled_agents ?? [],
    [requestedAgents],
  )
  const apply = (
    account: Account,
    action: AccountPolicyOutcome['action'],
    write: (targetIds: string[]) => Promise<readonly { id: string; reason: string }[]>,
    finish: (key: string, token: number, missed: readonly string[], targets: number) => void,
    token: number,
  ) => {
    const key = accountKey(account.provider, account.account)
    const targetIds = online.map((machine) => machine.machineId)
    void write(targetIds)
      .then((missed) => {
        report({
          account,
          action,
          targets: targetIds.length,
          missed: missed.map(({ id, reason }) => ({
            label: machines.find((machine) => machine.machineId === id)?.label ?? id,
            reason,
          })),
        })
        finish(key, token, missed.map((entry) => entry.id), targetIds.length)
      })
      .catch((error: unknown) => {
        report({
          account,
          action,
          targets: targetIds.length,
          missed: [],
          error: error instanceof Error ? error.message : String(error),
        })
        finish(key, token, targetIds, targetIds.length)
      })
  }

  const togglePaused = useStableCallback((account: Account, paused: boolean) => {
    const token = overrides.beginPause(accountKey(account.provider, account.account), paused)
    apply(
      account,
      paused ? 'pause' : 'resume',
      (targetIds) => setAccountPaused(targetIds, account.provider, account.account, paused),
      overrides.finishPause,
      token,
    )
  })

  const toggleAgentDisabled = useStableCallback((account: Account, agentId: string, disabled: boolean) => {
    const normalized = normalizeAgentId(agentId)
    const current = disabledFor(account).map(normalizeAgentId)
    const nextList = disabled
      ? [...new Set([...current, normalized])].sort()
      : current.filter((item) => item !== normalized)
    const token = overrides.beginDisabledAgents(accountKey(account.provider, account.account), nextList)
    apply(
      account,
      'agents',
      (targetIds) => setAccountDisabledAgents(targetIds, account.provider, account.account, nextList),
      overrides.finishDisabledAgents,
      token,
    )
  })

  return { online, requested, requestedAgents, disabledFor, togglePaused, toggleAgentDisabled }
}
