import { useWorkspaceInsets } from '~/interface/tm/workspace/insets'
import { WorkspaceTabCommand } from '~/interface/tm/workspace/WorkspaceTabCommand'
import type { SectionProps } from '~/interface/tm/workspace/sections'
import { IS_MACOS } from '~/features/tm/platform'
import { Loader } from '~/interface/Loader'
import { useCallback, useMemo, useRef, useState, type ReactNode } from 'react'
import { Link, systemColor, type Href } from 'one'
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
import { accountReason, ACCOUNTS_HINT, AGENT_ACCESS, defaultTitle, useAccountChanges } from '~/features/dashboard/accountActions'
import { ADD_MACHINE, useAddMachine, useMachineChanges, versionText } from '~/features/dashboard/machineActions'
import { useSignInFlow } from '~/features/dashboard/accountSignIn'
import { AccountSignIn } from '~/interface/tm/AccountSignIn'
import { FlowSheet } from '~/interface/tm/FlowSheet'
import { HarnessLogo } from '~/interface/tm/modelLogos'
import {
  accountAgentOptions,
  accountKey,
  accountLabel,
  accountMachineStatuses,
  accountNeedsSignIn,
  accountPolicyFailure,
  accountViews,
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
import { ActionButton, Section, Switch as ShellSwitch } from '~/interface/tm/shellParts'

import { useShellOverviewCards, useShellOverviewCardsSource } from '~/interface/tm/useShellOverviewCards'
import { style } from 'one'
import * as UI from 'one/ui'
import { clearingTabBar, column, fill, quietScroll, row, scrollY, singleLine, smallButton, textSize } from '~/interface/layout'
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

const dashboardScrollContent = style(column, { alignItems: 'center', paddingBottom: clearingTabBar(48) })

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

const accountRemoveRow = style(row, { paddingTop: 'var(--c-space-3)' })
const sectionBar = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 'var(--c-space-2)' })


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

// web and macOS: the native app's Fleet page (mobile/next/Fleet.native.tsx).
// the fleet at a glance as tiles, then each provider account with its usage and
// a switch that pauses it on every online machine.

const TINT = { green: 'green10', yellow: 'yellow10', orange: 'orange10', red: 'red10', gray: 'color9' } as const
type Tint = keyof typeof TINT

const MAX_WIDTH = 980

export function FleetSidebar({ selection }: Pick<SectionProps, 'selection'>) {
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
  const prevScope = useCallback(() => stepScope(-1), [stepScope])
  const nextScope = useCallback(() => stepScope(1), [stepScope])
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
      testID={`fleet-scope-account-${account.provider}-${account.account}`}
      icon={<ProviderMark provider={account.provider} tint={status.color} size={14} />}
      label={label}
      count={paused ? undefined : quota ? `${Math.round(quota.left)}%` : status.label}
      selected={scope === `account:${key}`}
      onPress={() => selectScope(`account:${key}`)}
    />
  )
  return (
    <div {...sidebarScroll} ref={sidebarElRef} data-testid="fleet-sidebar" onKeyDown={handleSidebarKeyDown}>
      <WorkspaceTabCommand tab="fleet" id="chat.previous" onRun={prevScope} enabled={orderedScopes.length > 1} />
      <WorkspaceTabCommand tab="fleet" id="chat.next" onRun={nextScope} enabled={orderedScopes.length > 1} />
      <div {...sidebarBody} style={top ? { paddingTop: top } : undefined}>
        <SidebarRow
          testID="fleet-scope-overview"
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
                  testID={`fleet-scope-machine-${machine.machineId}`}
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

export function FleetDetail({ selection }: Pick<SectionProps, 'selection'>) {
  const { top: topInset, wide, active: tabActive } = useWorkspaceInsets()
  const openWorkspaceRoute = useWorkspaceRoute()
  const { cards, machineRows } = useShellOverviewCards()
  const machines = overviewMachines(cards, machineRows)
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
  const signIn = useSignInFlow()
  const changes = useAccountChanges()
  const addMachine = useAddMachine()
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

  const accountDetail = (account: Account, onClose: () => void) => {
    const key = accountKey(account.provider, account.account)
    const disabledAgents = disabledFor(account)
    return (
      <AccountDetail
        account={account}
        paused={requested.get(key) ?? account.status === 'paused'}
        disabledAgents={disabledAgents}
        agents={accountAgentOptions(catalogAgents, disabledAgents)}
        machineStatuses={accountMachineStatuses(accounts.rows, machines, account.provider, account.account)}
        onlineCount={online.length}
        onToggleAgent={(agentId, disabled) => toggleAgentDisabled(account, agentId, disabled)}
        onTogglePaused={(next) => togglePaused(account, next)}
        refreshing={accounts.refreshing.has(key)}
        now={now}
        onRefresh={() => void accounts.refreshAccount(account.provider, account.account)}
        onSignIn={() => signIn.begin(account.provider, account.account)}
        isDefault={changes.isDefault(account)}
        onMakeDefault={() => changes.makeDefault(account)}
        onRemove={() => changes.remove(account, onClose)}
        onClose={onClose}
      />
    )
  }

  return (
    <div {...scrollY}>
      <AccountSignIn flow={signIn} />
      <FlowSheet open={addMachine.open} step={addMachine.step} onClose={addMachine.close} />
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
              {accountDetail(focusedAccount, () => selectScope('overview'))}
            </>
          ) : (
            <>
          {!IS_MACOS || accounts.syncing || accounts.refreshing.size ? (
            <div {...dashboardHeader}>
              {!IS_MACOS && <span {...dashboardTitle}>Fleet</span>}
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

          <div {...providerGroup}>
            <div {...sectionBar}>
              <span {...accountDetailSubhead}>Machines</span>
              <ActionButton label="Join with link" onPress={addMachine.join} />
              <ActionButton label={ADD_MACHINE} systemImage="plus" onPress={addMachine.begin}>
                <Plus size={13} color="color11" />
              </ActionButton>
            </div>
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
          </div>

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
          <div {...sectionBar}>
            <span {...accountDetailSubhead}>Accounts</span>
            <ActionButton
              label="Add account"
              systemImage="plus"
              disabled={online.length === 0}
              onPress={() => signIn.begin()}
            >
              <Plus size={13} color="color11" />
            </ActionButton>
          </div>

          {accountGroups.map((group) => (
            <div key={group.provider} {...providerGroup}>
              <span {...accountStatus}>{providerTitle(group.provider)}</span>
              <Tiles>{group.views.map(renderAccountCard)}</Tiles>
            </div>
          ))}

          {openAccount ? accountDetail(openAccount, () => setOpenAccountKey(undefined)) : null}

          {all.length ? (
            <span {...pausedAccountHint}>
              {ACCOUNTS_HINT}
            </span>
          ) : null}
            </>
          )}
        </div>
      </div>
    </div>
  )
}

export const FleetNarrow = FleetDetail

export function FleetMachine({ id }: { id: string }) {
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
  onSignIn,
  isDefault,
  onMakeDefault,
  onRemove,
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
  onSignIn: () => void
  isDefault: boolean
  onMakeDefault: () => void
  onRemove: () => void
  onClose: () => void
}) {
  const status = STATUS[paused ? 'paused' : account.status] ?? STATUS.unknown
  const reason = accountReason(account, paused, now)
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

      {accountNeedsSignIn(account, machineStatuses) ? (
        <div {...machineDetailItem}>
          <div {...accountDetails}>
            <span {...textSize[3]}>Signed out</span>
            <span {...accountDetailHint}>Sign in again to use it on all your Macs.</span>
          </div>
          <ActionButton label="Sign in" primary onPress={onSignIn} />
        </div>
      ) : null}
      <div {...machineDetailItem}>
        <div {...accountDetails}>
          <span {...textSize[3]}>Let agents pick it</span>
          {reason ? <span {...accountDetailHint}>{reason}</span> : null}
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
          <span {...textSize[3]}>{defaultTitle(account)}</span>
          <span {...accountDetailHint}>Used when nothing else is chosen.</span>
        </div>
        {isDefault ? <Check size={15} color="green10" /> : <ActionButton label="Make default" onPress={onMakeDefault} />}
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
        {AGENT_ACCESS}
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
                {disabled ? <span {...accountDisabledHint}>Won’t pick this account</span> : null}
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
      <div {...accountRemoveRow}>
        <ActionButton label="Remove account" onPress={onRemove} />
      </div>
    </div>
  )
}

function MachineDetail({ machine, harnesses }: { machine: OverviewMachine; harnesses: readonly HarnessVersionRow[] }) {
  const row = useTeamMachineMachineRows().find((candidate) => candidate.machine_id === machine.machineId)
  const changes = useMachineChanges(machine.machineId)
  const { version } = changes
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
      <div {...sectionBar}>
        <span {...machineDetailTitle}>
          {machine.label}
        </span>
        <ActionButton label="Rename" onPress={() => changes.rename(machine.label)} />
      </div>
      {IS_MACOS && machine.online && row?.label ? (
        <Link href={`/machine/${encodeURIComponent(row.label)}/screen` as Href} asChild>
          <UI.Button {...shareScreenButton}>Share screen</UI.Button>
        </Link>
      ) : null}
      <div {...machineDetailItem}>
        <div {...accountDetails}>
          <span {...textSize[3]}>Team Machine</span>
          <span {...accountDetailHint}>{versionText(version)}</span>
        </div>
        {version.state === 'behind' ? <ActionButton label="Update" primary disabled={!machine.online} onPress={() => changes.update()} /> : null}
      </div>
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
