import { useWorkspaceInsets } from '~/interface/tm/workspace/insets'
import type { SectionProps } from '~/interface/tm/workspace/sections'
import { IS_MACOS } from '~/features/tm/platform'
import { Loader } from '~/interface/Loader'
import { useCallback, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link, systemColor, useCommand, type Href } from 'one'
import { useTeamMachineCommands, useTeamMachineMachineRows } from '~/features/tm/store'
import { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import { useWorkspaceRoute } from '~/interface/tm/workspace/useWorkspaceRoute'
import { ArrowLeft, Calendar, Check, Clock, Gauge, OctagonX, Pause, Plus, X } from '~/interface/icons/lucide'
import { desktopDashboardScope, useDesktopDashboardScope } from '~/interface/tm/controlRoomSelection'
import {
  SIDEBAR_ICON_COLOR,
  SIDEBAR_SELECTED_ICON_COLOR,
  SidebarDivider,
  SidebarRow,
  SidebarSectionLabel,
} from '~/interface/tm/sidebarParts'
import { HarnessLogo } from '~/interface/tm/modelLogos'
import {
  accountAgentOptions,
  accountKey,
  accountLabel,
  accountMachineStatuses,
  accountPolicyFailure,
  accountViews,
  ADDABLE_PROVIDERS,
  bytes,
  dashboardAgentOptions,
  disabledAgentsSummary,
  hourLine,
  loadTint,
  machineHarnessVersions,
  machineSessionCountLabel,
  machineWorkload,
  normalizeAgentId,
  percent,
  providerTitle,
  STATUS,
  summary,
  tileHourResetClock,
  tileResetClock,
  usage,
  usageLine,
  useAccountPolicyActions,
  useAccounts,
  type Account,
  type AccountMachineStatus,
  type AccountView,
  type DashboardAgentOption,
  type HarnessVersionRow,
} from '~/features/dashboard/dashboardModel'
import { overviewMachines, type OverviewMachine } from '~/interface/tm/overviewModel'
import { useNowTick } from '~/interface/tm/useNowTick'
import { OverviewCard, OverviewStat, OverviewStats } from '~/interface/tm/OverviewCard'
import { ActionButton, Section, Select as ShellSelect, Switch as ShellSwitch } from '~/interface/tm/shellParts'

import { useShellOverviewCards, useShellOverviewCardsSource } from '~/interface/tm/useShellOverviewCards'
import { style } from 'one'
import * as UI from 'one/ui'
import { column, fill, quietScroll, row, scrollY, singleLine, smallButton, textSize } from '~/interface/layout'
import { ink } from '~/interface/ink'

const sidebarScroll = style(scrollY, quietScroll, fill, { minHeight: 0 })
const sidebarBody = style(column, { paddingBottom: 16, gap: 1 })
const scopeBackButton = style(row, {
  alignItems: 'center',
  gap: 6,
  alignSelf: 'flex-start',
  padding: '4px 0',
  userSelect: 'none',
})
const scopeBackText = style(textSize[2], { fontWeight: '500', color: 'var(--color10)' })

const panelBackground = 'light-dark(rgba(0, 0, 0, 0.035), rgba(255, 255, 255, 0.055))'

const dashboardScrollContent = style(column, { alignItems: 'center', paddingBottom: 48 })

const dashboard = style(column, {
  width: '100%',
  paddingLeft: 'var(--c-space-5)',
  paddingRight: 'var(--c-space-5)',
  paddingTop: 'var(--c-space-4)',
  gap: 'var(--c-space-5)',
})

const dashboardHeader = style(row, { alignItems: 'center', gap: 'var(--c-space-3)' })

const dashboardTitle = style(textSize[7], fill, { fontWeight: '700' })

const emptyMachines = style(textSize[3], { color: 'var(--color10)' })

const tileHeading = style(row, { alignItems: 'center', gap: 'var(--c-space-1-5)' })

const tileTitle = style(textSize[3], fill, singleLine, { fontWeight: '600' })

const machineStatusDot = style(column, { width: 7, height: 7, borderRadius: 4 })

const tileDetail = style(textSize[1], singleLine, {
  color: 'var(--color10)',
  fontVariantNumeric: 'tabular-nums',
})

const accountMetaRow = style(row, {
  alignItems: 'center',
  justifyContent: 'space-between',
  gap: 'var(--c-space-2)',
})

const metaStat = style(row, {
  alignItems: 'center',
  gap: 4,
  minWidth: 0,
})

const hourStat = style(row, {
  alignItems: 'center',
  gap: 4,
  flexShrink: 0,
})

const hourResetLabel = style(textSize[1], singleLine, {
  color: 'var(--color9)',
  fontVariantNumeric: 'tabular-nums',
})

const hourPercent = style(textSize[1], singleLine, {
  color: 'var(--color11)',
  fontWeight: '500',
  fontVariantNumeric: 'tabular-nums',
  flexShrink: 0,
})

const accountError = style(textSize[3], { color: 'var(--red10)' })

const accountWarning = style(textSize[3], { color: 'var(--orange10)' })

const accountDisabledHint = style(textSize[1], singleLine, { color: 'var(--red10)' })

const accountDetailPanel = style(column, {
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: panelBackground,
  padding: 'var(--c-space-3) var(--c-space-4)',
  gap: 'var(--c-space-3)',
})

const accountDetailHeader = style(row, { alignItems: 'center', gap: 'var(--c-space-2-5)' })

const accountDetailSubhead = style(textSize[2], {
  fontWeight: '600',
  color: 'var(--color10)',
  marginTop: 'var(--c-space-1)',
})

const accountDetailHint = style(textSize[1], { color: 'var(--color9)' })

const closeIconButton = style(row, {
  width: 28,
  height: 28,
  alignItems: 'center',
  justifyContent: 'center',
  borderRadius: 999,
  border: 'none',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})

const addAccountBar = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 'var(--c-space-2)' })

const addAccountForm = style(column, {
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: panelBackground,
  padding: 'var(--c-space-3) var(--c-space-4)',
  gap: 'var(--c-space-2-5)',
})

const addAccountFields = style(row, { flexWrap: 'wrap', gap: 'var(--c-space-2)', alignItems: 'center' })

const formControl = style(textSize[2], {
  height: 30,
  minWidth: 210,
  flex: '1 1 210px',
  maxWidth: 280,
  paddingLeft: 10,
  paddingRight: 10,
  borderRadius: 'var(--c-radius-2)',
  borderWidth: 0,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.045), rgba(255, 255, 255, 0.07))',
  color: 'var(--color12)',
})
const addAccountSelectWrap = style(row, { minWidth: 120, flexShrink: 0, alignItems: 'center' })

const accountDetails = style(column, fill, { gap: 'var(--c-space-1)', minWidth: 0 })

const accountName = style(textSize[4], singleLine, { fontWeight: '600' })

const accountEmail = style(textSize[2], singleLine, { color: 'var(--color10)' })

const accountStatus = style(textSize[2], { color: 'var(--color10)' })

const pausedAccountHint = style(textSize[2], { color: 'var(--color9)', marginTop: 'var(--c-space--3)' })

const machineDetail = style(column, {
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: panelBackground,
  padding: 'var(--c-space-2) var(--c-space-4)',
  marginTop: 'var(--c-space-3)',
})

const machineDetailTitle = style(textSize[4], {
  fontWeight: '600',
  paddingTop: 'var(--c-space-2)',
  paddingBottom: 'var(--c-space-2)',
})

const machineDetailItem = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-3)',
  paddingTop: 'var(--c-space-1-5)',
  paddingBottom: 'var(--c-space-1-5)',
})

const machineDetailLabel = style(textSize[3], fill, { color: 'var(--color10)' })

const providerGroup = style(column, { gap: 'var(--c-space-2)' })

const tilesRow = style({ display: 'grid', gridTemplateColumns: 'repeat(auto-fill, minmax(220px, 1fr))', gap: 'var(--c-space-2-5)' })

const meterRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })

const meterColumn = style(column, fill)

const barBox = style(column, {
  height: 4,
  borderRadius: 2,
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.08), rgba(255, 255, 255, 0.12))',
  overflow: 'hidden',
})

const dashboardTile = style(column, {
  minWidth: 0, gap: 'var(--c-space-2)', padding: 'var(--c-space-3)',
  borderRadius: 'var(--c-radius-4)', backgroundColor: panelBackground,
})
const interactiveTile = style(dashboardTile, {
  backgroundColor: {
    default: panelBackground,
    hover: ink.hover,
    active: ink.pressed,
  },
})
const selectedTile = style(dashboardTile, {
  backgroundColor: 'light-dark(rgba(0, 0, 0, 0.075), rgba(255, 255, 255, 0.11))',
})
const selectedInteractiveTile = style(interactiveTile, {
  backgroundColor: {
    default: 'light-dark(rgba(0, 0, 0, 0.075), rgba(255, 255, 255, 0.11))',
    hover: 'light-dark(rgba(0, 0, 0, 0.095), rgba(255, 255, 255, 0.14))',
    active: ink.pressed,
  },
})
const accountFigure = style(textSize[2], {
  fontWeight: '600',
  textAlign: 'right',
  fontVariantNumeric: 'tabular-nums',
  flexShrink: 0,
})
const meterFigure = style(accountFigure, { minWidth: 34 })
const barFill = style(column, { height: '100%', borderRadius: 2 })

const shareScreenButton = style(smallButton, { alignSelf: 'flex-start', marginBottom: 'var(--c-space-2)' })

// web and macOS: the native app's Dashboard tab (mobile/next/Dashboard.native.tsx).
// the fleet at a glance as tiles, then each provider account with its usage and
// a switch that pauses it on every online machine.

const TINT = { green: 'green10', yellow: 'yellow10', orange: 'orange10', red: 'red10', gray: 'color9' } as const
type Tint = keyof typeof TINT

const MAX_WIDTH = 980

export function DashboardSidebar({ selection }: Pick<SectionProps, 'selection'>) {
  const { top, active: tabActive } = useWorkspaceInsets()
  const { cards, machineRows } = useShellOverviewCards()
  const machines = overviewMachines(cards, machineRows)
  const accounts = useAccounts(tabActive)
  const storedScope = useDesktopDashboardScope()
  const scope = selection ? selection.id ?? 'overview' : storedScope
  const selectScope = selection?.select ?? desktopDashboardScope.set
  const online = machines.filter((machine) => machine.online)
  const all = accounts.groups.flatMap((group) => group.accounts)
  const sidebarElRef = useRef<HTMLDivElement | null>(null)
  const overviewSelected = scope === 'overview'
  const scopeGroups = accountViews(all)
  const orderedScopes = useMemo(
    () => [
      'overview',
      ...machines.map((machine) => `machine:${machine.machineId}`),
      ...scopeGroups.flatMap((group) => group.views).map((view) => `account:${view.key}`),
    ],
    [machines, scopeGroups],
  )
  const stepScope = useCallback((offset: number, focusRow = false) => {
    if (!orderedScopes.length) return
    const currentIndex = orderedScopes.indexOf(scope)
    const nextIndex = currentIndex < 0
      ? 0
      : Math.max(0, Math.min(orderedScopes.length - 1, currentIndex + offset))
    const nextScope = orderedScopes[nextIndex]
    if (!nextScope) return
    selectScope(nextScope)
    if (focusRow) {
      requestAnimationFrame(() => {
        const buttons = sidebarElRef.current?.querySelectorAll('button')
        ;(buttons?.[nextIndex] as HTMLElement | undefined)?.focus?.()
      })
    }
  }, [orderedScopes, scope, selectScope])
  useCommand('chat.previous', () => stepScope(-1), { enabled: tabActive && orderedScopes.length > 1 })
  useCommand('chat.next', () => stepScope(1), { enabled: tabActive && orderedScopes.length > 1 })
  const handleSidebarKeyDown = useCallback((event: React.KeyboardEvent<HTMLDivElement>) => {
    const { key } = event
    if (key === 'ArrowDown') {
      event.preventDefault()
      stepScope(1, true)
    } else if (key === 'ArrowUp') {
      event.preventDefault()
      stepScope(-1, true)
    } else if (key === 'Home') {
      event.preventDefault()
      stepScope(-orderedScopes.length, true)
    } else if (key === 'End') {
      event.preventDefault()
      stepScope(orderedScopes.length, true)
    }
  }, [orderedScopes.length, stepScope])
  const renderScopeAccount = ({ account, key, label, paused, status, quota }: AccountView) => (
    <SidebarRow
      key={key}
      testID={`dashboard-scope-account-${account.provider}-${account.account}`}
      icon={<ProviderMark provider={account.provider} tint={status.color} size={14} />}
      label={label}
      count={paused ? undefined : quota ? `${Math.round(quota.left)}%` : status.label}
      selected={scope === `account:${key}`}
      onPress={() => selectScope(`account:${key}`)}
    />
  )
  return (
    <div {...sidebarScroll} ref={sidebarElRef} data-testid="dashboard-sidebar" onKeyDown={handleSidebarKeyDown}>
      <div {...sidebarBody} style={top ? { paddingTop: top } : undefined}>
        <SidebarRow
          testID="dashboard-scope-overview"
          icon={<Gauge size={15} color={overviewSelected ? SIDEBAR_SELECTED_ICON_COLOR : SIDEBAR_ICON_COLOR} />}
          label="Overview"
          count={machines.length ? `${online.length}/${machines.length}` : undefined}
          selected={overviewSelected}
          onPress={() => selectScope('overview')}
        />
        {machines.length > 0 ? (
          <>
            <SidebarDivider />
            <SidebarSectionLabel title="Machines" />
            {machines.map((machine) => {
              const id = `machine:${machine.machineId}`
              const selected = scope === id
              const load = machine.online && machine.cpuIdlePercent != null ? 100 - machine.cpuIdlePercent : null
              return (
                <SidebarRow
                  key={machine.machineId}
                  testID={`dashboard-scope-machine-${machine.machineId}`}
                  icon={
                    <div
                      {...machineStatusDot}
                      style={{
                        backgroundColor: machine.online ? 'var(--green10)' : 'var(--color7)',
                      }}
                    />
                  }
                  label={machine.label}
                  count={machine.online ? (load == null ? `${machine.agentCount}` : `${Math.round(load)}%`) : 'Off'}
                  selected={selected}
                  dimmed={!machine.online}
                  onPress={() => selectScope(id)}
                />
              )
            })}
          </>
        ) : null}
        {all.length > 0 ? (
          <>
            <SidebarDivider />
            <SidebarSectionLabel title="Accounts" />
            {scopeGroups.flatMap((group) => group.views).map(renderScopeAccount)}
          </>
        ) : null}
      </div>
    </div>
  )
}

export function DashboardDetail({ selection }: Pick<SectionProps, 'selection'>) {
  const { top: topInset, wide, active: tabActive } = useWorkspaceInsets()
  const openWorkspaceRoute = useWorkspaceRoute()
  const { cards, machineRows } = useShellOverviewCards()
  const machines = overviewMachines(cards, machineRows)
  const { startAccountAdd, setSelectedSessionId } = useTeamMachineCommands()
  const accounts = useAccounts(tabActive)
  const catalogRows = useMachineConfigCatalogGlobals(tabActive).rows
  const catalogAgents = dashboardAgentOptions(catalogRows)
  const [missed, setMissed] = useState<string>()
  const [localMachineId, setLocalMachineId] = useState<string>()
  const [localAccountKey, setLocalAccountKey] = useState<string>()
  const storedScope = useDesktopDashboardScope()
  const scope = selection ? selection.id ?? 'overview' : storedScope
  const selectScope = selection?.select ?? desktopDashboardScope.set
  const routedDetail = wide || !!selection
  const openMachineId = routedDetail
    ? (scope.startsWith('machine:') ? scope.slice('machine:'.length) : undefined)
    : localMachineId
  const openAccountKey = routedDetail
    ? (scope.startsWith('account:') ? scope.slice('account:'.length) : undefined)
    : localAccountKey
  const setOpenMachineId = (id: string | undefined) => {
    if (routedDetail) selectScope(id ? `machine:${id}` : 'overview')
    else setLocalMachineId(id)
  }
  const setOpenAccountKey = (key: string | undefined) => {
    if (routedDetail) selectScope(key ? `account:${key}` : 'overview')
    else setLocalAccountKey(key)
  }
  const [addOpen, setAddOpen] = useState(false)
  const [addProvider, setAddProvider] = useState<string>('claude')
  const [addName, setAddName] = useState('')
  const [addMachineId, setAddMachineId] = useState('')
  const [adding, setAdding] = useState(false)
  const [addFeedback, setAddFeedback] = useState<string>()
  const now = useNowTick(60_000, tabActive)

  const online = machines.filter((machine) => machine.online)
  const sessions = machines.reduce((total, machine) => total + machine.agentCount, 0)
  const activeSessions = machines.reduce((total, machine) => total + (machine.activeCount ?? 0), 0)
  const all = accounts.groups.flatMap((group) => group.accounts)
  const usable = all.filter((account) => STATUS[account.status]?.usable).length
  const openMachine = machines.find((machine) => machine.machineId === openMachineId)
  const openAccount = all.find((account) => accountKey(account.provider, account.account) === openAccountKey)
  const focusedMachine = routedDetail ? openMachine : undefined
  const focusedAccount = routedDetail ? openAccount : undefined
  const loads = online.flatMap((machine) => (machine.cpuIdlePercent == null ? [] : [100 - machine.cpuIdlePercent]))
  const averageLoad = loads.length ? loads.reduce((total, load) => total + load, 0) / loads.length : null
  const { requested, disabledFor, togglePaused, toggleAgentDisabled } = useAccountPolicyActions(
    all,
    accounts.machineId,
    machines,
    (outcome) => {
      const failure = accountPolicyFailure(outcome)
      setMissed(failure && `${failure.title}: ${failure.detail.replaceAll('\n', '; ')}`)
    },
  )

  const accountGroups = accountViews(all, requested)
  const renderAccountCard = ({ account, key, label, paused, status, quota }: AccountView) => {
    const reset = quota ? tileResetClock(quota, now) : undefined
    const hourReset = quota ? tileHourResetClock(quota, now) : undefined
    const disabledAgents = disabledFor(account)
    const disabledText = disabledAgentsSummary(disabledAgents, catalogAgents)
    const selected = openAccountKey === key
    return (
      <Tile
        key={key}
        label={`${label}, ${status.label}${disabledText ? `, ${disabledText}` : ''}`}
        selected={selected}
        onPress={() => setOpenAccountKey(selected ? undefined : key)}
      >
        <div {...tileHeading} data-testid={`account-card-${account.provider}-${account.account}`}>
          <ProviderMark provider={account.provider} tint={status.color} size={14} />
          <span {...tileTitle}>{account.account}</span>
          {account.active ? <Check size={12} color="accent10" /> : null}
          {disabledAgents.length > 0 ? (
            <span aria-label={disabledText} data-testid={`account-disabled-indicator-${account.provider}-${account.account}`}>
              <OctagonX size={12} color="red10" />
            </span>
          ) : null}
          {paused ? <Pause size={12} color="color10" /> : null}
          <span {...accountFigure} style={{ color: `var(--${TINT[status.color]})` }}>
            {quota ? `${Math.round(quota.left)}%` : '–'}
          </span>
        </div>
        <Bar label={`${label} usage left`} value={quota?.left ?? null} tint={status.color} />
        <div {...accountMetaRow}>
          {!reset ? (
            <span {...tileDetail} style={status !== STATUS.active ? { color: `var(--${TINT[status.color]})` } : undefined}>
              {status.label}
            </span>
          ) : (
            <span {...metaStat}>
              {quota?.label === '5h' ? <Clock size={11} color="color9" /> : <Calendar size={11} color="color9" />}
              <span {...tileDetail}>{reset}</span>
            </span>
          )}
          {quota?.hour ? (
            <span {...hourStat}>
              <Clock size={11} color="color9" />
              {hourReset ? <span {...hourResetLabel}>{hourReset}</span> : null}
              <span {...hourPercent} style={paused ? { color: 'var(--color9)' } : undefined}>
                {Math.round(quota.hour.left)}%
              </span>
            </span>
          ) : null}
        </div>
      </Tile>
    )
  }

  const submitAddAccount = () => {
    const targetMachine = addMachineId || online[0]?.machineId || ''
    const cleanName = addName.trim()
    if (!targetMachine || !cleanName || adding) return
    setAdding(true)
    setAddFeedback(undefined)
    void startAccountAdd(targetMachine, addProvider, cleanName)
      .then((sessionId) => {
        const label = machines.find((machine) => machine.machineId === targetMachine)?.label ?? targetMachine
        setAddName('')
        setAddOpen(false)
        setAddFeedback(`Started ${providerTitle(addProvider)} ${cleanName} sign-in on ${label}.`)
        if (sessionId) setSelectedSessionId(sessionId)
      })
      .catch((error: unknown) => {
        setAddFeedback(error instanceof Error ? error.message : String(error))
      })
      .finally(() => setAdding(false))
  }

  return (
    <div {...scrollY}>
      <div {...dashboardScrollContent} style={topInset > 0 ? { paddingTop: topInset } : undefined}>
        <div {...dashboard} style={{ maxWidth: MAX_WIDTH }}>
          {focusedMachine ? (
            <>
              <UI.Button
                {...scopeBackButton}
                aria-label="Back to Overview"
                onClick={() => selectScope('overview')}
              >
                <ArrowLeft size={14} color="color10" />
                <span {...scopeBackText}>Overview</span>
              </UI.Button>
              <MachineDetail machine={focusedMachine} harnesses={machineHarnessVersions(accounts.rows, focusedMachine.machineId)} />
            </>
          ) : focusedAccount ? (
            <>
              <UI.Button
                {...scopeBackButton}
                aria-label="Back to Overview"
                onClick={() => selectScope('overview')}
              >
                <ArrowLeft size={14} color="color10" />
                <span {...scopeBackText}>Overview</span>
              </UI.Button>
              <AccountDetail
                account={focusedAccount}
                paused={requested.get(accountKey(focusedAccount.provider, focusedAccount.account)) ?? focusedAccount.status === 'paused'}
                disabledAgents={disabledFor(focusedAccount)}
                agents={accountAgentOptions(catalogAgents, disabledFor(focusedAccount))}
                machineStatuses={accountMachineStatuses(accounts.rows, machines, focusedAccount.provider, focusedAccount.account)}
                onlineCount={online.length}
                onToggleAgent={(agentId, disabled) => toggleAgentDisabled(focusedAccount, agentId, disabled)}
              onTogglePaused={(next) => togglePaused(focusedAccount, next)}
              refreshing={accounts.refreshing.has(accountKey(focusedAccount.provider, focusedAccount.account))}
              now={now}
              onRefresh={() => void accounts.refreshAccount(focusedAccount.provider, focusedAccount.account)}
                onClose={() => selectScope('overview')}
              />
            </>
          ) : (
            <>
          {!IS_MACOS || accounts.syncing || accounts.refreshing.size ? (
            <div {...dashboardHeader}>
              {!IS_MACOS && <span {...dashboardTitle}>Dashboard</span>}
              {accounts.syncing || accounts.refreshing.size ? <Loader /> : null}
            </div>
          ) : null}

          {machines.length ? (
            <OverviewCard>
              <OverviewStats>
                <OverviewStat value={`${online.length}/${machines.length}`} label="Online" tone={online.length < machines.length ? 'orange' : undefined} />
                <OverviewStat value={`${activeSessions}/${sessions}`} label="Active" />
                <OverviewStat value={averageLoad == null ? '–' : `${Math.round(averageLoad)}%`} label="Avg CPU" tone={averageLoad != null && averageLoad >= 85 ? 'red' : undefined} />
                {all.length ? <OverviewStat value={`${usable}/${all.length}`} label="Accounts ready" tone={usable === 0 ? 'red' : undefined} /> : null}
              </OverviewStats>
            </OverviewCard>
          ) : null}

          <Section title="Machines">
            {machines.length === 0 ? (
              <span {...emptyMachines}>
                No machines connected
              </span>
            ) : (
              <Tiles>
                {machines.map((machine) => {
                  const load = machine.online && machine.cpuIdlePercent != null ? 100 - machine.cpuIdlePercent : null
                  const open = machine.machineId === openMachineId
                  return (
                    <Tile
                      key={machine.machineId}
                      label={`${machine.label}, ${summary(machine)}`}
                      selected={open}
                      onPress={() => {
                        if (!openWorkspaceRoute({ pathname: '/machine/[id]', params: { id: machine.machineId } })) {
                          setOpenMachineId(open ? undefined : machine.machineId)
                        }
                      }}
                    >
                      <div {...tileHeading}>
                        <span {...tileTitle}>
                          {machine.label}
                        </span>
                        <div
                          {...machineStatusDot}
                          style={{ backgroundColor: machine.online ? 'var(--green10)' : 'var(--color7)' }}
                        />
                      </div>
                      <Meter
                        value={load}
                        label={`${machine.label} CPU load`}
                        tint={load == null ? 'gray' : loadTint(load)}
                        figure={load == null ? '–' : `${Math.round(load)}%`}
                      />
                      <span {...tileDetail}>
                        {machineSessionCountLabel(machine)}
                      </span>
                    </Tile>
                  )
                })}
              </Tiles>
            )}
            {openMachine ? <MachineDetail machine={openMachine} harnesses={machineHarnessVersions(accounts.rows, openMachine.machineId)} /> : null}
          </Section>

          {accounts.error ? (
            <span {...accountError}>
              Couldn't load accounts: {accounts.error}
            </span>
          ) : null}
          {missed ? (
            <span {...accountWarning}>
              {missed}
            </span>
          ) : null}
          {addFeedback ? (
            <span {...accountStatus}>
              {addFeedback}
            </span>
          ) : null}

          <div {...addAccountBar}>
            <span {...accountDetailSubhead}>Accounts</span>
            <ActionButton
              label="Add account"
              systemImage="plus"
              disabled={online.length === 0}
              onPress={() => {
                if (!addMachineId && online[0]) setAddMachineId(online[0].machineId)
                setAddOpen((open) => !open)
              }}
            >
              <Plus size={13} color="color11" />
            </ActionButton>
          </div>

          {addOpen ? (
            <div {...addAccountForm} data-testid="add-account-form">
              <div {...addAccountFields}>
                <div {...addAccountSelectWrap}>
                  <ShellSelect
                    label="Provider"
                    options={ADDABLE_PROVIDERS.map((provider) => ({ value: provider, label: providerTitle(provider) }))}
                    value={addProvider}
                    onChange={setAddProvider}
                  />
                </div>
                <input
                  {...formControl}
                  aria-label="Account name"
                  placeholder="Account name (e.g. work)"
                  value={addName}
                  onChange={(event) => setAddName(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') submitAddAccount()
                  }}
                />
                <div {...addAccountSelectWrap}>
                  <ShellSelect
                    label="Machine for sign-in"
                    options={online.map((machine) => ({ value: machine.machineId, label: machine.label }))}
                    value={addMachineId || online[0]?.machineId || ''}
                    onChange={setAddMachineId}
                  />
                </div>
                <ActionButton
                  label={adding ? 'Starting…' : 'Sign in'}
                  primary
                  disabled={adding || !addName.trim() || online.length === 0}
                  onPress={submitAddAccount}
                />
              </div>
              <span {...accountDetailHint}>
                Runs tm account add on the Mac you pick so you can sign in and sync it across the fleet.
              </span>
            </div>
          ) : null}

          {accountGroups.map((group) => (
            <div key={group.provider} {...providerGroup}>
              <span {...accountStatus}>{providerTitle(group.provider)}</span>
              <Tiles>{group.views.map(renderAccountCard)}</Tiles>
            </div>
          ))}

          {openAccount ? (
            <AccountDetail
              account={openAccount}
              paused={requested.get(accountKey(openAccount.provider, openAccount.account)) ?? openAccount.status === 'paused'}
              disabledAgents={disabledFor(openAccount)}
              agents={accountAgentOptions(catalogAgents, disabledFor(openAccount))}
              machineStatuses={accountMachineStatuses(accounts.rows, machines, openAccount.provider, openAccount.account)}
              onlineCount={online.length}
              onToggleAgent={(agentId, disabled) => toggleAgentDisabled(openAccount, agentId, disabled)}
              onTogglePaused={(next) => togglePaused(openAccount, next)}
              refreshing={accounts.refreshing.has(accountKey(openAccount.provider, openAccount.account))}
              now={now}
              onRefresh={() => void accounts.refreshAccount(openAccount.provider, openAccount.account)}
              onClose={() => setOpenAccountKey(undefined)}
            />
          ) : null}

          {all.length ? (
            <span {...pausedAccountHint}>
              Open an account to pause it, refresh its usage or limit it to specific agents. A paused account is skipped by automatic routing on every online machine.
            </span>
          ) : null}
            </>
          )}
        </div>
      </div>
    </div>
  )
}

export const DashboardNarrow = DashboardDetail

export function DashboardMachine({ id }: { id: string }) {
  const { cards, machineRows } = useShellOverviewCardsSource()
  const accounts = useAccounts()
  const machine = overviewMachines(cards, machineRows).find((candidate) => candidate.machineId === id)
  return machine ? (
    <MachineDetail
      machine={machine}
      harnesses={machineHarnessVersions(accounts.rows, machine.machineId)}
    />
  ) : null
}

const MACHINE_STATE_LABEL: Record<AccountMachineStatus['state'], { label: string; tint: Tint }> = {
  works: { label: 'Works', tint: 'green' },
  signed_out: { label: 'Signed out', tint: 'red' },
  missing: { label: 'Missing', tint: 'orange' },
  unknown: { label: 'Not reported', tint: 'gray' },
}

function AccountDetail({
  account,
  paused,
  disabledAgents,
  agents,
  machineStatuses,
  onlineCount,
  onToggleAgent,
  onTogglePaused,
  refreshing,
  now,
  onRefresh,
  onClose,
}: {
  account: Account
  paused: boolean
  disabledAgents: readonly string[]
  agents: readonly DashboardAgentOption[]
  machineStatuses: readonly AccountMachineStatus[]
  onlineCount: number
  onToggleAgent: (agentId: string, disabled: boolean) => void
  onTogglePaused: (paused: boolean) => void
  refreshing: boolean
  now: number
  onRefresh: () => void
  onClose: () => void
}) {
  const status = STATUS[paused ? 'paused' : account.status] ?? STATUS.unknown
  const quota = usage(account)
  const disabledSet = new Set(disabledAgents.map(normalizeAgentId))
  return (
    <div {...accountDetailPanel} data-testid="account-detail-panel">
      <div {...accountDetailHeader}>
        <ProviderMark provider={account.provider} tint={status.color} size={22} />
        <div {...accountDetails}>
          <div {...tileHeading}>
            <span {...accountName}>
              {accountLabel(account)}
            </span>
            {disabledSet.size > 0 ? <OctagonX size={13} color="red10" /> : null}
          </div>
          {account.identity?.email ? <span {...accountEmail}>{account.identity.email}</span> : null}
        </div>
        <UI.Button {...closeIconButton} aria-label="Close account details" onClick={onClose}>
          <X size={15} color="color10" />
        </UI.Button>
      </div>

      <div {...machineDetailItem}>
        <div {...accountDetails}>
          <span {...textSize[3]}>Enable for automatic routing</span>
          <span {...accountDetailHint}>{status.label}</span>
        </div>
        <Switch
          label={paused ? `Resume ${accountLabel(account)}` : `Pause ${accountLabel(account)}`}
          on={!paused}
          disabled={onlineCount === 0}
          onChange={(on) => onTogglePaused(!on)}
        />
      </div>
      <div {...machineDetailItem}>
        <div {...accountDetails}>
          <span {...textSize[3]}>Usage</span>
          <span {...accountDetailHint}>{quota ? usageLine(quota.label, quota, now) : 'Not reported yet'}</span>
          {quota?.hour ? <span {...accountDetailHint}>{hourLine(quota.hour, now)}</span> : null}
        </div>
        <ActionButton label={refreshing ? 'Refreshing…' : 'Refresh'} disabled={refreshing} onPress={onRefresh} />
      </div>

      <span {...accountDetailSubhead}>Agents</span>
      <span {...accountDetailHint}>
        Disable automatic routing for specific agents without pausing this account globally. Your own launches still work.
      </span>
      {agents.length === 0 ? (
        <span {...accountDetailHint}>No agents configured yet.</span>
      ) : (
        agents.map((agent) => {
          const disabled = disabledSet.has(agent.id)
          return (
            <div {...machineDetailItem} key={agent.id}>
              <div {...accountDetails}>
                <span {...textSize[3]}>{agent.label}</span>
                {disabled ? <span {...accountDisabledHint}>Disabled for automatic routing</span> : null}
              </div>
              <Switch
                label={disabled ? `Enable ${account.account} for ${agent.label}` : `Disable ${account.account} for ${agent.label}`}
                on={!disabled}
                disabled={onlineCount === 0}
                onChange={(enabled) => onToggleAgent(agent.id, !enabled)}
              />
            </div>
          )
        })
      )}

      {machineStatuses.length > 0 ? (
        <>
          <span {...accountDetailSubhead}>Machines</span>
          {machineStatuses.map((entry) => {
            const info = MACHINE_STATE_LABEL[entry.state]
            return (
              <div {...machineDetailItem} key={entry.machineId}>
                <span {...machineDetailLabel}>{entry.label}</span>
                <span {...textSize[3]} style={{ color: `var(--${TINT[info.tint]})` }}>
                  {info.label}
                </span>
              </div>
            )
          })}
        </>
      ) : null}
    </div>
  )
}

function MachineDetail({ machine, harnesses }: { machine: OverviewMachine; harnesses: readonly HarnessVersionRow[] }) {
  const row = useTeamMachineMachineRows().find((candidate) => candidate.machine_id === machine.machineId)
  const load = machine.cpuIdlePercent == null ? null : 100 - machine.cpuIdlePercent
  const rows: [string, string][] = [
    ['Status', machine.online ? 'Online' : 'Offline'],
    ['Role', machine.role === 'self' ? 'This daemon' : 'Peer'],
    ['Sessions', machineSessionCountLabel(machine)],
    ['CPU load', load == null ? 'Unavailable' : percent(load)],
    ['Memory available', bytes(machine.memoryAvailableBytes)],
    ['Disk free', bytes(machine.diskFreeBytes)],
    ['Battery', machine.batteryPercent == null ? 'Unavailable' : `${machine.batteryPercent}%`],
    ...machineWorkload(row, Date.now()),
  ]
  return (
    <div {...machineDetail}>
      <span {...machineDetailTitle}>
        {machine.label}
      </span>
      {IS_MACOS && machine.online && row?.label ? (
        <Link href={`/machine/${encodeURIComponent(row.label)}/screen` as Href} asChild>
          <UI.Button {...shareScreenButton}>Share screen</UI.Button>
        </Link>
      ) : null}
      {rows.map(([label, value]) => (
        <div {...machineDetailItem} key={label}>
          <span {...machineDetailLabel}>
            {label}
          </span>
          <span {...textSize[3]}>{value}</span>
        </div>
      ))}
      {harnesses.length > 0 ? (
        <>
          <span {...accountDetailSubhead}>Harnesses</span>
          {harnesses.map((harness) => (
            <div {...machineDetailItem} key={harness.name}>
              <span {...machineDetailLabel}>{harness.name}</span>
              <span
                {...textSize[3]}
                style={{ color: harness.installed ? 'var(--color12)' : 'var(--color9)' }}
              >
                {harness.installed ? harness.version || 'Installed' : 'Not installed'}
              </span>
            </div>
          ))}
        </>
      ) : null}
    </div>
  )
}

function Tiles({ children }: { children: ReactNode }) {
  return (
    <div {...tilesRow}>
      {children}
    </div>
  )
}

function Tile({
  label,
  selected,
  onPress,
  children,
}: {
  label: string
  selected?: boolean
  onPress?: () => void
  children: ReactNode
}) {
  return (
    <div
      {...(onPress ? (selected ? selectedInteractiveTile : interactiveTile) : (selected ? selectedTile : dashboardTile))}
      aria-label={label}
      role={onPress ? 'button' : undefined}
      onClick={onPress}
    >
      {children}
    </div>
  )
}

function Meter({ value, tint, figure, label }: { value: number | null; tint: Tint; figure: string; label: string }) {
  return (
    <div {...meterRow}>
      <div {...meterColumn}>
        <Bar value={value} tint={tint} label={label} />
      </div>
      <span {...meterFigure} style={{ color: `var(--${TINT[tint]})` }}>
        {figure}
      </span>
    </div>
  )
}

function Bar({ value, tint, label }: { value: number | null; tint: Tint; label: string }) {
  return (
    <UI.Progress.Root value={value} aria-label={label}>
      <UI.Progress.Track {...barBox}>
        <UI.Progress.Indicator {...barFill} style={{ ...(value == null ? { width: 0 } : {}), backgroundColor: `var(--${TINT[tint]})` }} />
      </UI.Progress.Track>
    </UI.Progress.Root>
  )
}

function ProviderMark({ provider, tint, size }: { provider: string; tint: Tint; size: number }) {
  const color = IS_MACOS && tint === 'gray' ? systemColor.tertiaryLabel : `var(--${TINT[tint]})`
  return <HarnessLogo harness={provider} size={size} color={color} />
}

function Switch({
  label,
  on,
  disabled,
  onChange,
}: {
  label: string
  on: boolean
  disabled?: boolean
  onChange: (on: boolean) => void
}) {
  return <ShellSwitch label={label} checked={on} disabled={disabled} onCheckedChange={onChange} />
}
