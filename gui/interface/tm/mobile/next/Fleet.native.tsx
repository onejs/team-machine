import { requestMachineChats } from '../machineChatFilter'
import { onTabReselect } from '../tabReselect'
import { openFocusedChat, showShellChats } from './openFocusedChat'
import { type Href, One, Stack, style, systemColor, useIsFocused, useRouter, useSafeAreaInsets, useWindowSize, type VirtualListHandle } from 'one'
import { Skinned } from 'one/skin'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { type ComponentProps, createContext, memo, type ReactNode, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { Alert } from '~/interface/platform/alert'
import { useTeamMachineCommands, useTeamMachineMachineRows, useTeamMachineMachineRowsSelector } from '~/features/tm/store'
import { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import { machineResourceHistory } from '~/features/tm/data/machine/queries'
import { useQuery } from '~/features/tm/zeroClient'
import { useZeroReadState } from '~/features/tm/zero/zeroReadState'
import { useZeroListScroll } from '~/features/tm/zero/scrollUpdates'
import {
  PROVIDER_MARKS,
  accountAgentOptions,
  accountKey,
  accountLabel,
  accountMachineStatuses,
  accountNeedsSignIn,
  accountPolicyFailure,
  accountViews,
  dashboardAgentOptions,
  hourLine,
  loadTint,
  machineHarnessVersions,
  machineSessionCountLabel,
  machineWorkload,
  normalizeAgentId,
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
import { formatByteCountShort, formatStatusDuration, overviewMachines, type OverviewMachine } from '../../overviewModel'
import { useNowTick } from '../../useNowTick'
import { useStableCallback } from '../../useStableCallback'
import { useSession } from '~/features/session/useSession'
import type { MachineResourceSample, SessionRow } from '~/features/tm/zeroSchema'
import { useFloatingPip } from '../../FloatingPip'
import { NativeChoice, NativeForm, NativeSection } from '~/ui/NativeChoice.ios'
import { accountReason, ACCOUNTS_HINT, AGENT_ACCESS, defaultTitle, useAccountChanges } from '~/features/dashboard/accountActions'
import { ADD_MACHINE, useAddMachine, useMachineChanges, versionText } from '~/features/dashboard/machineActions'
import { useSignInFlow } from '~/features/dashboard/accountSignIn'
import { AccountSignIn } from '../../AccountSignIn'
import { FlowSheet } from '../../FlowSheet'
import { NativeFormSheet } from '../../NativeFormSheet.ios'
import { TabStack } from './TabStack.native'
import { OverviewStat, OverviewStats } from './OverviewStats.native'
import { InsetListRow } from './InsetListRow.native'
import { SHEET_EDGE, useSheetEdges } from './SheetStack.native'
import { column, fill, row, singleLine } from '~/interface/layout'
import { HostedSymbol } from '../../HostedSymbol.native'
import { MachineResourceChart } from './MachineResourceTrend.native'
import {
  accountTransitionName,
  getCubeTransitionEnabled,
  machineTransitionName,
  runTypedViewTransition,
  useActiveViewTransition,
  useCubeTransitionEnabled,
} from './viewTransition'
import { useHeldValue } from '../useStableMenuActions'
import { useDockBesideChat } from './dockSheetColumn'
import { useFleetMachineSessions } from '../../fleetSessions'

const Swift = iOS
const EMPTY_RESOURCE_POINTS: readonly MachineResourceSample[] = []

// the fleet's machines with their session counts, held while the page is hidden
function useFleetMachines(active: boolean) {
  const [held, setHeld] = useState<ReturnType<typeof overviewMachines>>()
  const observe = active || !held
  const sessions = useFleetMachineSessions(observe)
  const machineRows = useTeamMachineMachineRows(observe)
  const hasRealMachines = Boolean(machineRows && machineRows.length > 0)
  const machines = useHeldValue((previous: ReturnType<typeof overviewMachines> | undefined) => {
    if (!machineRows || machineRows.length === 0) return previous ?? []
    const byId = new Map(previous?.map((machine) => [machine.machineId, machine]))
    const next = overviewMachines(sessions, machineRows).map((machine) => {
      const before = byId.get(machine.machineId)
      // sampling timestamps and home disk readings are only used by machine detail.
      return before &&
        before.label === machine.label &&
        before.role === machine.role &&
        before.online === machine.online &&
        before.agentCount === machine.agentCount &&
        before.activeCount === machine.activeCount &&
        before.cpuIdlePercent === machine.cpuIdlePercent &&
        before.batteryPercent === machine.batteryPercent &&
        before.memoryAvailableBytes === machine.memoryAvailableBytes &&
        before.diskFreeBytes === machine.diskFreeBytes
        ? before : machine
    })
    return previous?.length === next.length && next.every((machine, index) => machine === previous[index])
      ? previous : next
  }, [hasRealMachines, machineRows, sessions])
  if (machines !== held && (active || (!held && hasRealMachines && machines.length > 0))) setHeld(machines)
  return held ?? machines
}

// the dashboard (specs/mobile-dashboard.md): the fleet at a
// glance, then each machine and each provider account in native inset grouped
// sections. a machine row pushes its screen; an account row's switch pauses or
// resumes it on every online machine.
// the SwiftUI image templates these raster marks in each account's status color.
const TILE_MARK_SIZE = { frameWithWidthAndHeightAndAlignment: { width: 14, height: 14, alignment: 'center' } } as const

function useAccountActions(
  all: readonly Account[],
  accountsMachineId: string | undefined,
  machines: readonly OverviewMachine[],
) {
  const actions = useAccountPolicyActions(all, accountsMachineId, machines, (outcome) => {
    const failure = accountPolicyFailure(outcome)
    if (failure) Alert.alert(failure.title, failure.detail)
  })
  const togglePaused = useStableCallback((account: Account, paused: boolean) => {
    void One.Haptics.selection()
    actions.togglePaused(account, paused)
  })
  const toggleAgentDisabled = useStableCallback((account: Account, agentId: string, disabled: boolean) => {
    void One.Haptics.selection()
    actions.toggleAgentDisabled(account, agentId, disabled)
  })
  return { ...actions, togglePaused, toggleAgentDisabled }
}

export const Fleet = memo(function Fleet({
  active,
  sessionId,
  title,
}: {
  active: boolean
  // the open chat, whose machine and account head the list.
  sessionId?: string
  // the tab shell's page title: titled, the list is the root of the tab's stack.
  title?: string
}) {
  const machines = useFleetMachines(active)
  const [seen, setSeen] = useState(active)
  if (active && !seen) setSeen(true)
  const [seeded, setSeeded] = useState(false)
  const keepQueries = title !== undefined
  const observe = active || keepQueries || !seeded
  const accounts = useAccounts(observe)
  const liveCatalog = useMachineConfigCatalogGlobals(observe)
  if (
    !seeded &&
    observe &&
    !accounts.syncing &&
    (liveCatalog.rows.length > 0 || liveCatalog.result.type === 'complete')
  ) {
    setSeeded(true)
  }
  const catalogRows = useHeldValue<typeof liveCatalog.rows>(
    (previous) =>
      ((active || keepQueries) && (liveCatalog.rows.length > 0 || liveCatalog.result.type === 'complete')) || !previous?.length
        ? liveCatalog.rows
        : previous,
    [active, keepQueries, liveCatalog.result.type, liveCatalog.rows],
  )
  const live = useMemo(
    () => ({ machines, accounts, catalogRows }),
    [accounts, catalogRows, machines],
  )
  const [held, hold] = useState(live)
  if (
    held !== live &&
    (active || keepQueries ||
      (!seen &&
        ((held.machines.length === 0 && live.machines.length > 0) ||
          (held.accounts.groups.length === 0 && live.accounts.groups.length > 0) ||
          (held.catalogRows.length === 0 && live.catalogRows.length > 0))))
  ) {
    hold(live)
  }
  return (
    <DashboardContent
      active={active}
      machines={held.machines}
      accounts={held.accounts}
      catalogRows={held.catalogRows}
      sessionId={sessionId}
      title={title}
    />
  )
})

const DashboardContent = memo(function DashboardContent({
  active,
  machines,
  accounts,
  catalogRows,
  sessionId,
  title,
}: {
  active: boolean
  machines: readonly OverviewMachine[]
  accounts: ReturnType<typeof useAccounts>
  catalogRows: ReturnType<typeof useMachineConfigCatalogGlobals>['rows']
  sessionId?: string
  title?: string
}) {
  const router = useRouter()
  const liveChat = useSession(active ? sessionId : undefined).session
  const chat = useHeldValue<typeof liveChat>(
    (previous) => (active || !sessionId ? liveChat : previous),
    [active, liveChat, sessionId],
  )
  const catalogAgents = useMemo(() => dashboardAgentOptions(catalogRows), [catalogRows])
  const [sheetAccountKey, setSheetAccountKey] = useState<string | null>(null)
  const signIn = useSignInFlow()
  const changes = useAccountChanges()
  const addMachine = useAddMachine()
  const addMac = useStableCallback(() => {
    void One.Haptics.selection()
    addMachine.begin()
  })
  const addAccount = useStableCallback(() => {
    void One.Haptics.selection()
    signIn.begin()
  })
  // reset countdowns read against a ticking clock, not the render that
  // happened to last change: a quiet tab otherwise froze "resets in 3h".
  const now = useNowTick(60_000, active)
  const inTab = title !== undefined

  const sessions = machines.reduce((total, machine) => total + machine.agentCount, 0)
  const activeSessions = machines.reduce((total, machine) => total + (machine.activeCount ?? 0), 0)
  const all = useMemo(() => accounts.groups.flatMap((group) => group.accounts), [accounts.groups])
  const usable = all.filter((account) => STATUS[account.status]?.usable).length
  const { online, requested, requestedAgents, disabledFor, togglePaused, toggleAgentDisabled } =
    useAccountActions(all, accounts.machineId, machines)

  const openMachine = useStableCallback((machineId: string) => {
    const href = (!inTab && sessionId && One.platform === 'ios'
      ? `/session/${encodeURIComponent(sessionId)}/machine/${encodeURIComponent(machineId)}`
      : `/machine/${encodeURIComponent(machineId)}`) as Href
    if (inTab) {
      if (getCubeTransitionEnabled()) {
        void runTypedViewTransition(machineTransitionName(machineId), ['cube-up'], () => router.push(href))
      } else {
        void router.push(href, { zoom: machineTransitionName(machineId) })
      }
    } else {
      router.push(href)
    }
  })
  const openAccount = useStableCallback((key: string) => {
    if (inTab) void router.push(`/account/${encodeURIComponent(key)}` as Href, { zoom: accountTransitionName(key) })
    else setSheetAccountKey(key)
  })
  const loads = online.flatMap((machine) => {
    const reading = machine.cpuIdlePercent == null ? null : 100 - machine.cpuIdlePercent
    return reading == null ? [] : [reading]
  })
  const averageLoad = loads.length ? loads.reduce((total, load) => total + load, 0) / loads.length : null
  const fetching = accounts.syncing || accounts.refreshing.size > 0
  const [pullRefreshing, setPullRefreshing] = useState(false)
  const pullReloadRef = useRef<Promise<unknown> | null>(null)
  const handlePullRefresh = useCallback(() => {
    if (pullRefreshing) return
    pullReloadRef.current = accounts.reload()
    setPullRefreshing(true)
  }, [accounts, pullRefreshing])
  useEffect(() => {
    if (!pullRefreshing) return
    let active = true
    const pending = pullReloadRef.current ?? Promise.resolve()
    // wait until refreshing:true has committed before clearing so fast-settling
    // reloads still drive PeachTableList's true -> false endRefreshing transition.
    void Promise.resolve(pending).finally(() => {
      if (pullReloadRef.current === pending) pullReloadRef.current = null
      if (active) setPullRefreshing(false)
    })
    return () => {
      active = false
    }
  }, [pullRefreshing])
  const insets = useSafeAreaInsets()
  const [tilesReady, setTilesReady] = useState(!inTab)
  if (!tilesReady && (accounts.loaded || accounts.error) && machines.length > 0) setTilesReady(true)
  const initialRead = useZeroReadState({
    complete: tilesReady || !!accounts.error,
    hasRows: false,
    awaiting: inTab,
  })
  // a phone's width, or the open Duo's list, fits a tile's figures only two across
  const beside = useDockBesideChat() && !inTab
  const tileColumns = useWindowSize().width - insets.left - insets.right < 400 || beside ? 2 : 3
  const items = useMemo((): DashboardListItem[] => {
    if (initialRead === 'loading') return []
    const result: DashboardListItem[] = [{ kind: 'heading', key: 'machines', title: 'Machines' }]
    if (machines.length === 0) {
      result.push({ kind: 'no-machines', key: 'no-machines' })
    }
    for (let index = 0; index < machines.length; index += tileColumns) {
      const chunk = machines.slice(index, index + tileColumns)
      result.push({ kind: 'machines', key: `machines:${chunk[0].machineId}`, machines: chunk, first: index === 0 })
    }
    if (all.length > 0 || accounts.error) result.push({ kind: 'heading', key: 'accounts', title: 'Accounts' })
    accountViews(all, requested).forEach((group, groupIndex) => {
      result.push({ kind: 'provider', key: `provider:${group.provider}`, title: providerTitle(group.provider) })
      for (let index = 0; index < group.views.length; index += ACCOUNT_COLUMNS) {
        const chunk = group.views.slice(index, index + ACCOUNT_COLUMNS)
        result.push({ kind: 'accounts', key: `accounts:${chunk[0].key}`, views: chunk, first: index === 0 && groupIndex === 0 })
      }
    })
    return result
  }, [all, initialRead, machines, requested, tileColumns])
  const renderMachine = useCallback((machine: OverviewMachine) => (
    <MachineTile
      key={machine.machineId}
      machine={machine}
      zoom={inTab}
      onOpen={openMachine}
    />
  ), [inTab, openMachine])
  const renderAccount = useCallback(({ account, key, paused, status, quota }: AccountView) => (
    <AccountCard
      key={key}
      account={account}
      status={status}
      paused={paused}
      disabledCount={disabledFor(account).length}
      zoom={inTab}
      quota={quota}
      now={now}
      onOpen={openAccount}
    />
  ), [disabledFor, inTab, now, openAccount])
  const renderItem = useCallback((item: DashboardListItem) => {
    switch (item.kind) {
      case 'heading':
        return <div {...(inTab ? dashboardHeading : sheetHeading)} style={FOOTNOTE}>{item.title}</div>
      case 'no-machines':
        return (
          <InsetListRow first last gap={0} flat={!inTab}>
            <div style={{ font: '-apple-system-body', color: systemColor.secondaryLabel }}>No machines connected</div>
          </InsetListRow>
        )
      case 'machines':
        return <TileRow columns={tileColumns} testID={item.first ? 'dashboard-machines' : undefined}>{item.machines.map(renderMachine)}</TileRow>
      case 'accounts':
        return <TileRow columns={ACCOUNT_COLUMNS} testID={item.first ? 'dashboard-accounts' : undefined}>{item.views.map(renderAccount)}</TileRow>
      case 'provider':
        return <div {...providerLabel} style={FOOTNOTE}>{item.title}</div>
    }
  }, [inTab, renderAccount, renderMachine, tileColumns])
  const listContentInset = useMemo(
    () => ({ top: inTab ? insets.top + 8 : 8, bottom: insets.bottom }),
    [inTab, insets.bottom, insets.top],
  )
  const edges = useSheetEdges()
  const listContentStyle = useMemo(
    () => ({ ...edges, paddingBottom: 12 }),
    [edges],
  )
  const listRefresh = useMemo(
    () => (inTab ? { refreshing: pullRefreshing, offset: insets.top, onRefresh: handlePullRefresh } : undefined),
    [handlePullRefresh, inTab, insets.top, pullRefreshing],
  )
  const listRef = useRef<VirtualListHandle>(null)
  const onListScroll = useZeroListScroll(active)
  useEffect(() => {
    if (!inTab) return
    return onTabReselect('fleet', () => {
      listRef.current?.scrollTo({ y: -listContentInset.top, animated: true })
    })
  }, [inTab, listContentInset.top])
  const listHeader = useMemo(
    () => (
      <div {...dashboardOverview}>
        {chat ? (
          <ChatOverview
            session={chat}
            machines={machines}
            accounts={all}
            requested={requested}
            requestedAgents={requestedAgents}
            now={now}
            onOpenMachine={openMachine}
            onOpenAccount={openAccount}
          />
        ) : null}
        <OverviewStats>
          <OverviewStat value={machines.length ? `${online.length}/${machines.length}` : '–'} label="Online" tint={online.length < machines.length ? 'systemOrange' : undefined} />
          <OverviewStat value={machines.length ? `${activeSessions}/${sessions}` : '–'} label="Active" />
          <OverviewStat value={averageLoad == null ? '–' : `${Math.round(averageLoad)}%`} label="Avg CPU" tint={averageLoad != null && averageLoad >= 85 ? 'systemRed' : undefined} />
          <OverviewStat value={all.length ? `${usable}/${all.length}` : '–'} label="Accounts" tint={all.length && usable === 0 ? 'systemRed' : undefined} />
        </OverviewStats>
      </div>
    ),
    [activeSessions, all, averageLoad, chat, machines, now, online.length, openAccount, openMachine, requested, requestedAgents, sessions, usable],
  )
  const listFooter = useMemo(() => initialRead === 'loading' ? undefined : (
    <>
      {accounts.error ? (
        <InsetListRow first last gap={0} flat={!inTab}>
          <Swift.Label label={`Couldn't load accounts: ${accounts.error}`} systemImage="exclamationmark.triangle" />
        </InsetListRow>
      ) : null}
      {all.length > 0 ? (
        <div {...dashboardFooter} style={FOOTNOTE}>{ACCOUNTS_HINT}</div>
      ) : null}
      {!accounts.syncing || accounts.error ? (
        <>
        <InsetListRow first last={false} flat={!inTab}>
          <div {...addAccountRow}>
            <Swift.Button
              testID="dashboard-add-account"
              label="Add account"
              systemImage="plus.circle"
              swiftStyle={online.length === 0 ? { disabled: true } : undefined}
              onPress={addAccount}
            />
          </div>
        </InsetListRow>
        <InsetListRow first={false} last flat={!inTab}>
          <div {...addAccountRow}>
            <Swift.Button testID="dashboard-add-machine" label={ADD_MACHINE} systemImage="plus.circle" onPress={addMac} />
          </div>
        </InsetListRow>
        </>
      ) : null}
    </>
  ), [accounts.error, accounts.syncing, all.length, inTab, initialRead, online.length])
  const list = (
    <UI.VirtualList
      ref={listRef}
      data-testid="next-dashboard-list"
      items={items}
      itemKey={dashboardItemKey}
      renderItem={renderItem}
      estimatedRowHeight={90}
      // keep the viewport ready for tab switches; only scrolling needs the extra rows.
      overscan={inTab && !active ? 0 : undefined}
      onScroll={onListScroll}
      contentInset={listContentInset}
      contentStyle={listContentStyle}
      refresh={listRefresh}
      header={listHeader}
      footer={listFooter}
    />
  )
  const addAccountSheet = (
    <>
      <AccountSignIn flow={signIn} />
      <FlowSheet open={addMachine.open} step={addMachine.step} onClose={addMachine.close} />
    </>
  )
  const sheetAccount = sheetAccountKey ? all.find((candidate) => accountKey(candidate.provider, candidate.account) === sheetAccountKey) : undefined
  if (title === undefined) {
    return (
      <TileGround.Provider value="sheet">
        {list}
        {addAccountSheet}
        <NativeFormSheet
          open={sheetAccount !== undefined}
          title={sheetAccount ? accountLabel(sheetAccount) : ''}
          onOpenChange={(next) => { if (!next) setSheetAccountKey(null) }}
        >
          {sheetAccount ? (
            <AccountDetail
              account={sheetAccount}
              paused={requested.get(accountKey(sheetAccount.provider, sheetAccount.account)) ?? sheetAccount.status === 'paused'}
              disabledAgents={disabledFor(sheetAccount)}
              agents={accountAgentOptions(catalogAgents, disabledFor(sheetAccount))}
              machineStatuses={accountMachineStatuses(accounts.rows, machines, sheetAccount.provider, sheetAccount.account)}
              onlineCount={online.length}
              refreshing={accounts.refreshing.has(accountKey(sheetAccount.provider, sheetAccount.account))}
              now={now}
              onRefresh={() => accounts.refreshAccount(sheetAccount.provider, sheetAccount.account)}
              isDefault={changes.isDefault(sheetAccount)}
              onMakeDefault={() => changes.makeDefault(sheetAccount)}
              onRemove={() => changes.remove(sheetAccount, () => setSheetAccountKey(null))}
              onSignIn={() => {
                setSheetAccountKey(null)
                signIn.begin(sheetAccount.provider, sheetAccount.account)
              }}
              onTogglePaused={(paused) => togglePaused(sheetAccount, paused)}
              onToggleAgent={(agentId, disabled) => toggleAgentDisabled(sheetAccount, agentId, disabled)}
            />
          ) : (
            <Swift.EmptyView />
          )}
        </NativeFormSheet>
      </TileGround.Provider>
    )
  }
  return (
    <TabStack
      title={title}
      headerRightItems={fetching ? fetchingHeaderItems : undefined}
    >
      {list}
      {addAccountSheet}
    </TabStack>
  )
})

const TONE = {
  green: systemColor.systemGreen,
  yellow: systemColor.systemYellow,
  orange: systemColor.systemOrange,
  red: systemColor.systemRed,
  gray: systemColor.systemGray,
} as const
// dynamic type keywords with the system's leading, which the keyword alone resets.
const FOOTNOTE = { font: '-apple-system-footnote', lineHeight: 18 / 13 }

function ChatOverview({
  session,
  machines,
  accounts,
  requested,
  requestedAgents,
  now,
  onOpenMachine,
  onOpenAccount,
}: {
  session: SessionRow
  machines: readonly OverviewMachine[]
  accounts: readonly Account[]
  requested: ReadonlyMap<string, boolean>
  requestedAgents: ReadonlyMap<string, readonly string[]>
  now: number
  onOpenMachine: (id: string) => void
  onOpenAccount: (key: string) => void
}) {
  const age = session.started_at_ms ? formatStatusDuration(session.started_at_ms, now) : ''
  const machine = machines.find((candidate) => candidate.machineId === session.machine_id)
  const launch = session.launch_account
  const account = launch?.name
    ? accounts.find((candidate) => candidate.provider === launch.provider && candidate.account === launch.name)
    : undefined
  const key = account ? accountKey(account.provider, account.account) : undefined
  const paused = account && key && (requested.get(key) ?? account.status === 'paused')
  const disabledCount = account && key ? (requestedAgents.get(key) ?? account.disabled_agents ?? []).length : 0
  const quota = account && usage(account)
  const accountDetail = paused ? STATUS.paused.label : quota ? `${Math.round(quota.left)}%` : undefined
  const machineLoad = machine?.cpuIdlePercent
  const machineDetail = machine?.online === false ? 'Offline'
    : machineLoad == null ? undefined : `${Math.round(100 - machineLoad)}%`
  return (
    <Swift.HStack alignment="top" spacing={TILE_GAP} testID="dashboard-chat">
      <ChatOverviewColumn label="Active" value={age || '–'} />
      {account && key ? (
        <Swift.Button swiftStyle={TILE_BUTTON} onPress={() => onOpenAccount(key)}>
          <ChatOverviewColumn label="Account" value={launch?.name || '–'} detail={accountDetail} restricted={disabledCount > 0} />
        </Swift.Button>
      ) : (
        <ChatOverviewColumn label="Account" value={launch?.name || '–'} detail={accountDetail} />
      )}
      {machine ? (
        <Swift.Button
          testID="chat-machine-tile"
          accessibilityLabel={`${machine.label}, ${summary(machine)}`}
          swiftStyle={TILE_BUTTON}
          onPress={() => onOpenMachine(machine.machineId)}
        >
          <ChatOverviewColumn label="Machine" value={machine.label} detail={machineDetail} />
        </Swift.Button>
      ) : <ChatOverviewColumn label="Machine" value="–" />}
    </Swift.HStack>
  )
}

function ChatOverviewColumn({ label, value, detail, restricted }: { label: string; value: string; detail?: string; restricted?: boolean }) {
  return (
    <Swift.VStack alignment="leading" spacing={1} swiftStyle={TILE_FILL}>
      <Swift.Text text={label} swiftStyle={CHAT_OVERVIEW_LABEL} />
      <Swift.HStack alignment="firstTextBaseline" spacing={4}>
        <Swift.Text text={value} swiftStyle={TILE_TITLE} />
        {detail ? <Swift.Text text={detail} swiftStyle={CHAT_OVERVIEW_DETAIL} /> : null}
        {restricted ? <Swift.Image systemName="minus.circle.fill" swiftStyle={{ font: 'caption2', foregroundColor: 'red' }} /> : null}
      </Swift.HStack>
    </Swift.VStack>
  )
}

type DashboardListItem =
  | { kind: 'heading'; key: string; title: string }
  | { kind: 'no-machines'; key: string }
  | { kind: 'machines'; key: string; machines: readonly OverviewMachine[]; first: boolean }
  | { kind: 'accounts'; key: string; views: readonly AccountView[]; first: boolean }
  | { kind: 'provider'; key: string; title: string }

const dashboardItemKey = (item: DashboardListItem) => item.key
// the inset grouped rows' leading inset: headers, the overview, tile contents
// and account rows all start on it.
const dashboardHeading = style({ color: systemColor.secondaryLabel, padding: '12px 0 6px' })
// a sheet's tiles bring no padding of their own above their names
const sheetHeading = style(dashboardHeading, { paddingBottom: 12 })
const dashboardFooter = style({ color: systemColor.secondaryLabel, padding: '6px 0 0' })

function TileRow({ testID, columns, children }: { testID?: string; columns: number; children: ReactNode[] }) {
  const ground = useContext(TileGround)
  return (
    <div {...(ground === 'tab' ? tileRow : tileRowSheet)} data-testid={testID}>
      {children.map((child, index) => (
        <div key={index} {...tileCell}>{child}</div>
      ))}
      {Array.from({ length: columns - children.length }, (_, index) => (
        <div key={`spacer-${index}`} {...tileSpacer} />
      ))}
    </div>
  )
}

// flat 4pt capsule bar matching iOS linear ProgressView without hosting a
// SwiftUI UIHostingController inside every scrolling dashboard tile.
function TileBar({ value, tint, fullWidth }: {
  value: number | null
  tint: (typeof STATUS)[string]['color']
  fullWidth?: boolean
}) {
  const clamped = value == null ? 0 : Math.max(0, Math.min(100, value))
  return (
    <div {...(fullWidth ? progressTrackFull : progressTrackFlex)} style={value == null ? PROGRESS_MUTED : undefined}>
      {clamped > 0 ? (
        <div {...progressFill} style={{ width: `${clamped}%`, backgroundColor: TONE[tint] }} />
      ) : null}
    </div>
  )
}

// a tile's bar and its figure side by side; an unknown value leaves the bar
// empty.
function Meter({ value, tint, figure }: { value: number | null; tint: (typeof STATUS)[string]['color']; figure: string }) {
  return (
    <div {...meterRow}>
      <TileBar value={value} tint={tint} />
      <div {...meterFigure} style={{ color: value == null ? systemColor.secondaryLabel : TONE[tint] }}>
        {figure}
      </div>
    </div>
  )
}

// a tile takes the ground of the list's own cards: white on the tab's gray. on a sheet's
// glass it has none, and its text starts on the sheet's own edge.
const TileGround = createContext<'tab' | 'sheet'>('tab')

function Tile({
  testID,
  accessibilityLabel,
  zoomSource,
  viewTransitionName,
  compact,
  onPress,
  children,
}: {
  testID?: string
  accessibilityLabel?: string
  zoomSource?: string
  viewTransitionName?: string
  compact?: boolean
  onPress: () => void
  children: ReactNode
}) {
  const ground = useContext(TileGround)
  const tileStyle = compact
    ? (ground === 'tab' ? compactTileTab : compactTileSheet)
    : (ground === 'tab' ? tileTab : tileSheet)
  const button = (
    <Skinned
      as="button"
      skin="tile.card"
      type="button"
      {...tileStyle}
      style={viewTransitionName ? { viewTransitionName } : undefined}
      data-testid={testID}
      aria-label={accessibilityLabel}
      onClick={onPress}
    >
      {children}
    </Skinned>
  )
  return zoomSource ? <One.Zoom.Source id={zoomSource}>{button}</One.Zoom.Source> : button
}

const MachineTile = memo(function MachineTile({ machine, zoom, onOpen }: {
  machine: OverviewMachine
  zoom: boolean
  onOpen: (machineId: string) => void
}) {
  const cubeEnabled = useCubeTransitionEnabled()
  const transitionName = useActiveViewTransition(zoom && cubeEnabled ? machineTransitionName(machine.machineId) : undefined)
  const handlePress = useCallback(() => onOpen(machine.machineId), [machine.machineId, onOpen])
  return (
    <Tile
      testID={`machine-row-${machine.machineId}`}
      accessibilityLabel={`${machine.label}, ${summary(machine)}`}
      zoomSource={zoom && !cubeEnabled ? machineTransitionName(machine.machineId) : undefined}
      viewTransitionName={transitionName}
      onPress={handlePress}
    >
      <MachineTileBody machine={machine} />
    </Tile>
  )
})

function batterySymbol(percent: number) {
  if (percent >= 88) return 'battery.100percent' as const
  if (percent >= 63) return 'battery.75percent' as const
  if (percent >= 38) return 'battery.50percent' as const
  if (percent >= 13) return 'battery.25percent' as const
  return 'battery.0percent' as const
}

function batteryColor(percent: number) {
  if (percent <= 15) return systemColor.systemRed
  if (percent <= 30) return systemColor.systemOrange
  return systemColor.secondaryLabel
}

function memoryColor(bytes: number) {
  if (bytes < 2 * 1024 ** 3) return systemColor.systemRed
  if (bytes < 4 * 1024 ** 3) return systemColor.systemOrange
  return systemColor.secondaryLabel
}

function diskColor(bytes: number) {
  if (bytes < 10 * 1024 ** 3) return systemColor.systemRed
  if (bytes < 20 * 1024 ** 3) return systemColor.systemOrange
  return systemColor.secondaryLabel
}

// one machine's tile body: name + status dot, CPU meter, then a clean Apple-like
// resource row (memory + battery on laptops, memory + disk on desktops) and sessions.
function MachineTileBody({ machine }: { machine: OverviewMachine }) {
  const load = machine.online && machine.cpuIdlePercent != null ? 100 - machine.cpuIdlePercent : null
  const mem = machine.online ? machine.memoryAvailableBytes : null
  const disk = machine.online ? machine.diskFreeBytes : null
  const battery = machine.online ? machine.batteryPercent : null
  const memText = mem != null ? formatByteCountShort(mem) : ''
  const diskText = disk != null ? formatByteCountShort(disk) : ''
  const hasStats = Boolean(memText || battery != null || diskText)
  return (
    <>
      <div {...tileHeader}>
        <div {...tileTitle}>{machine.label}</div>
        {!machine.online ? (
          <div {...statusDot} style={{ backgroundColor: systemColor.systemRed }} />
        ) : null}
      </div>
      <Meter value={load} tint={load == null ? 'gray' : loadTint(load)} figure={load == null ? '–' : `${Math.round(load)}%`} />
      {hasStats ? (
        <div {...tileStatsRow}>
          {memText ? (
            <div {...tileStat}>
              <HostedSymbol name="memorychip" size={10} color={memoryColor(mem!)} box={12} />
              <div {...tileStatValue} style={{ color: memoryColor(mem!) }}>{memText}</div>
            </div>
          ) : null}
          {battery != null ? (
            <div {...tileStat}>
              <HostedSymbol name={batterySymbol(battery)} size={11} color={batteryColor(battery)} box={14} />
              <div {...tileStatValue} style={{ color: batteryColor(battery) }}>{`${Math.round(battery)}%`}</div>
            </div>
          ) : diskText ? (
            <div {...tileStat}>
              <HostedSymbol name="internaldrive" size={10} color={diskColor(disk!)} box={12} />
              <div {...tileStatValue} style={{ color: diskColor(disk!) }}>{diskText}</div>
            </div>
          ) : null}
        </div>
      ) : null}
      <div {...tileDetail}>
        {machineSessionCountLabel(machine)}
      </div>
    </>
  )
}

// an account at a glance: two compact lines separated by a slim weekly bar.
// line 1 carries the name, badges and weekly %; line 2 pairs the weekly reset
// with the 5h reset clock and %.
const AccountCard = memo(function AccountCard({
  account, status, paused, disabledCount, zoom, quota, now, onOpen,
}: {
  account: Account
  status: (typeof STATUS)[string]
  paused: boolean
  disabledCount: number
  zoom: boolean
  quota: ReturnType<typeof usage>
  now: number
  onOpen: (key: string) => void
}) {
  const key = accountKey(account.provider, account.account)
  const id = `${account.provider}-${account.account}`
  const mark = PROVIDER_MARKS[account.provider]
  const reset = quota ? tileResetClock(quota, now) : undefined
  const hourReset = quota ? tileHourResetClock(quota, now) : undefined
  const handlePress = useCallback(() => onOpen(key), [key, onOpen])
  return (
    <Tile
      testID={`account-card-${id}`}
      accessibilityLabel={`${accountLabel(account)}, ${status.label}${disabledCount ? `, disabled for ${disabledCount} agents` : ''}`}
      zoomSource={zoom ? accountTransitionName(key) : undefined}
      compact
      onPress={handlePress}
    >
      <div {...tileHeader}>
        {mark ? (
          <Swift.Image
            uri={mark}
            renderingMode="template"
            style={TILE_MARK_BOX}
            swiftStyle={{ ...TILE_MARK_SIZE, foregroundColor: status.color }}
          />
        ) : null}
        <div {...tileTitle}>{account.account}</div>
        {account.active ? <HostedSymbol name="checkmark.seal.fill" size={12} color={systemColor.systemBlue} box={14} /> : null}
        {disabledCount > 0 ? (
          <div data-testid={`account-disabled-indicator-${id}`} {...tileBadgeBox}>
            <HostedSymbol name="minus.circle.fill" size={11} color={systemColor.systemRed} box={13} />
          </div>
        ) : null}
        {paused ? <HostedSymbol name="pause.circle.fill" size={12} color={systemColor.secondaryLabel} box={14} /> : null}
        <div {...meterFigure} style={{ color: quota == null ? systemColor.secondaryLabel : TONE[status.color] }}>
          {quota ? `${Math.round(quota.left)}%` : '–'}
        </div>
      </div>
      <TileBar value={quota?.left ?? null} tint={status.color} fullWidth />
      <div {...tileStatsRow}>
        {!reset ? (
          <div {...tileReset} style={{ color: status === STATUS.active ? systemColor.secondaryLabel : TONE[status.color] }}>{status.label}</div>
        ) : (
          <div {...tileStat}>
            <HostedSymbol name={quota?.label === '5h' ? 'clock' : 'calendar'} size={10} color={systemColor.secondaryLabel} box={12} />
            <div {...tileReset}>{reset}</div>
          </div>
        )}
        {quota?.hour ? (
          <div {...tileHourGroup}>
            <HostedSymbol name="clock" size={10} color={systemColor.tertiaryLabel} box={12} />
            {hourReset ? <div {...tileHourReset}>{hourReset}</div> : null}
            <div {...tileHourPercent} style={paused ? { color: systemColor.tertiaryLabel } : undefined}>
              {`${Math.round(quota.hour.left)}%`}
            </div>
          </div>
        ) : null}
      </div>
    </Tile>
  )
})

const FETCHING = { controlSize: 'small', frameWithWidthAndHeightAndAlignment: { width: 36, height: 36, alignment: 'center' } } as const
const fetchingHeaderItems = () => [{
  type: 'custom' as const,
  element: <Swift.ProgressView testID="dashboard-fetching" swiftStyle={FETCHING} />,
}]
const TILE_GAP = 8
const ACCOUNT_COLUMNS = 2
const TILE_MARK_BOX = { width: 14, height: 14, flexShrink: 0 } as const
const PROGRESS_MUTED = { opacity: 0.4 } as const
const progressTrack = style({ height: 4, borderRadius: 2, backgroundColor: systemColor.tertiarySystemFill, overflow: 'hidden' })
const progressTrackFlex = style(progressTrack, { flex: 1, minWidth: 0 })
const progressTrackFull = style(progressTrack, { width: '100%' })
const progressFill = style({ height: '100%', borderRadius: 2 })
const tileRow = style(row, { alignItems: 'stretch', gap: TILE_GAP, paddingBottom: TILE_GAP })
const tileRowSheet = style(tileRow, { gap: SHEET_EDGE, paddingBottom: SHEET_EDGE })
const tileCell = style(row, { alignItems: 'stretch', flexGrow: 1, flexShrink: 1, flexBasis: 0, minWidth: 0 })
const tileSpacer = style({ flexGrow: 1, flexShrink: 1, flexBasis: 0, minWidth: 0 })
const tileBase = style(column, fill, {
  minHeight: 99,
  gap: 4,
  paddingTop: 10,
  paddingBottom: 10,
  paddingLeft: 10,
  paddingRight: 10,
  borderRadius: 12,
  borderWidth: 0,
  textAlign: 'left',
  color: systemColor.label,
  opacity: { default: 1, active: 0.6 },
})
const compactTileBase = style(tileBase, { minHeight: 74, gap: 6 })
const tileTab = style(tileBase, { backgroundColor: systemColor.secondarySystemGroupedBackground })
const tileSheet = style(tileBase, { padding: 0, minHeight: 0, borderRadius: 0, backgroundColor: 'transparent' })
const compactTileTab = style(compactTileBase, { backgroundColor: systemColor.secondarySystemGroupedBackground })
const compactTileSheet = style(tileSheet, { gap: 6 })
const tileHeader = style(row, { alignItems: 'center', gap: 5 })
const tileTitle = style(singleLine, fill, { fontSize: 15, fontWeight: '600', lineHeight: '19px', color: systemColor.label })
const tileBadgeBox = style(row, { alignItems: 'center', flexShrink: 0 })
const statusDot = style({ width: 7, height: 7, borderRadius: 4, flexShrink: 0 })
const meterRow = style(row, { alignItems: 'center', gap: 6 })
const meterFigure = style({ fontSize: 13, fontWeight: '600', lineHeight: '16px', fontVariantNumeric: 'tabular-nums', flexShrink: 0 })
const tileStatsRow = style(row, { alignItems: 'center', justifyContent: 'space-between', gap: 4 })
const tileStat = style(row, { alignItems: 'center', gap: 2.5, minWidth: 0 })
const tileHourGroup = style(row, { alignItems: 'center', gap: 3, flexShrink: 0 })
const tileStatValue = style(singleLine, { fontSize: 12, fontWeight: '500', lineHeight: '15px', fontVariantNumeric: 'tabular-nums' })
const tileDetail = style(singleLine, { fontSize: 13, lineHeight: '16px', color: systemColor.secondaryLabel })
const tileReset = style(singleLine, { fontSize: 12, lineHeight: '16px', color: systemColor.secondaryLabel, fontVariantNumeric: 'tabular-nums' })
const tileHourReset = style(singleLine, { fontSize: 12, lineHeight: '16px', color: systemColor.tertiaryLabel, fontVariantNumeric: 'tabular-nums' })
const tileHourPercent = style(singleLine, { fontSize: 12, fontWeight: '500', lineHeight: '16px', color: systemColor.secondaryLabel, fontVariantNumeric: 'tabular-nums', flexShrink: 0 })
const transitionHost = style(column, fill)
const addAccountRow = style(row, { alignItems: 'center', justifyContent: 'flex-start' })
const providerLabel = style(row, {
  padding: `4px 0 ${TILE_GAP}px`,
  color: systemColor.secondaryLabel,
})
const dashboardOverview = style(column, { gap: 10, paddingBlock: 6 })
const CHAT_OVERVIEW_LABEL = { textStyle: 'footnote', foregroundColor: 'secondary', lineLimitWithOptionalInt: 1 } as const
const TILE_BUTTON = { buttonStyle: 'plain' } as const
const ROW_SHAPE = { contentShape: 'rect' } as const
// each tile fills its share of the row on a quiet fill inside the card.
const TILE_FILL = {
  frameWithMinWidthAndIdealWidthAndMaxWidthAndMinHeightAndIdealHeightAndMaxHeightAndAlignment: {
    minWidth: 0,
    idealWidth: null,
    maxWidth: Infinity,
    minHeight: null,
    idealHeight: null,
    maxHeight: null,
    alignment: 'leading',
  },
} as const
const TILE_TITLE = { fontSize: 15, fontWeight: 'semibold', lineLimitWithOptionalInt: 1, minimumScaleFactor: 0.75 } as const
const TILE_DETAIL = { fontSize: 13, foregroundColor: 'secondary', lineLimitWithOptionalInt: 1 } as const
const CHAT_OVERVIEW_DETAIL = { ...TILE_DETAIL, monospacedDigit: true, minimumScaleFactor: 0.75 } as const

// one machine, pushed from the list: its state, its screen, its resources.
// it reads the live fleet, so the numbers move while it is open.
export function MachineScreen({ machineId }: { machineId: string }) {
  const sessions = useFleetMachineSessions()
  const selectMachineRow = useCallback(
    (rows: ReturnType<typeof useTeamMachineMachineRows>) =>
      rows.find((candidate) => candidate.machine_id === machineId),
    [machineId],
  )
  const machineRow = useTeamMachineMachineRowsSelector(selectMachineRow)
  const accounts = useAccounts(true)
  const selected = useMemo(
    () =>
      overviewMachines(sessions, machineRow ? [machineRow] : []).find(
        (machine) => machine.machineId === machineId,
      ),
    [machineId, machineRow, sessions],
  )
  const [history, historyRead] = useQuery(machineResourceHistory, { machine_id: machineId }, { enabled: selected !== undefined })
  const cubeEnabled = useCubeTransitionEnabled()
  const transitionName = useActiveViewTransition(cubeEnabled ? machineTransitionName(machineId) : undefined)
  return (
    <div
      {...transitionHost}
      style={
        transitionName
          ? { backgroundColor: systemColor.systemGroupedBackground, viewTransitionName: transitionName }
          : undefined
      }
    >
      <Stack.Screen options={{ title: selected?.label ?? machineId }} />
      {selected ? (
        <MachineDetail
          machine={selected}
          points={history?.points ?? EMPTY_RESOURCE_POINTS}
          reading={!history && historyRead.type !== 'complete'}
          harnesses={machineHarnessVersions(accounts.rows, selected.machineId)}
        />
      ) : null}
    </div>
  )
}

export function AccountScreen({ accountId }: { accountId: string }) {
  const router = useRouter()
  const sessions = useFleetMachineSessions()
  const machineRows = useTeamMachineMachineRows()
  const machines = useMemo(() => overviewMachines(sessions, machineRows), [machineRows, sessions])
  const accounts = useAccounts(true)
  const catalogRows = useMachineConfigCatalogGlobals().rows
  const catalogAgents = useMemo(() => dashboardAgentOptions(catalogRows), [catalogRows])
  const focused = useIsFocused()
  const now = useNowTick(60_000, focused)
  const all = useMemo(() => accounts.groups.flatMap((group) => group.accounts), [accounts.groups])
  const selected = all.find((candidate) => accountKey(candidate.provider, candidate.account) === accountId)
  const { online, requested, requestedAgents, disabledFor, togglePaused, toggleAgentDisabled } =
    useAccountActions(all, accounts.machineId, machines)
  const signIn = useSignInFlow()
  const changes = useAccountChanges()
  const title = selected ? accountLabel(selected) : ''
  return (
    <div {...transitionHost}>
      <Stack.Screen options={{ title }} />
      <AccountSignIn flow={signIn} />
      {selected ? (
        <AccountDetail
          account={selected}
          paused={requested.get(accountId) ?? selected.status === 'paused'}
          disabledAgents={disabledFor(selected)}
          agents={accountAgentOptions(catalogAgents, disabledFor(selected))}
          machineStatuses={accountMachineStatuses(accounts.rows, machines, selected.provider, selected.account)}
          onlineCount={online.length}
          refreshing={accounts.refreshing.has(accountId)}
          now={now}
          onRefresh={() => accounts.refreshAccount(selected.provider, selected.account)}
          isDefault={changes.isDefault(selected)}
          onMakeDefault={() => changes.makeDefault(selected)}
          onRemove={() => changes.remove(selected, () => router.back())}
          onSignIn={() => signIn.begin(selected.provider, selected.account)}
          onTogglePaused={(paused) => togglePaused(selected, paused)}
          onToggleAgent={(agentId, disabled) => toggleAgentDisabled(selected, agentId, disabled)}
        />
      ) : null}
    </div>
  )
}

const MACHINE_STATE_NATIVE = {
  works: { label: 'Works', icon: 'checkmark.circle.fill', color: 'green' },
  signed_out: { label: 'Signed out', icon: 'exclamationmark.circle.fill', color: 'red' },
  missing: { label: 'Missing', icon: 'minus.circle', color: 'orange' },
  unknown: { label: 'Not reported', icon: 'questionmark.circle', color: 'secondary' },
} as const satisfies Record<AccountMachineStatus['state'], {
  label: string
  icon: ComponentProps<typeof Swift.Image>['systemName']
  color: 'green' | 'red' | 'orange' | 'secondary'
}>

function AccountDetail({
  account,
  paused,
  disabledAgents,
  agents,
  machineStatuses,
  onlineCount,
  refreshing,
  now,
  onRefresh,
  onSignIn,
  isDefault,
  onMakeDefault,
  onRemove,
  onTogglePaused,
  onToggleAgent,
  swiftStyle,
}: {
  account: Account
  paused: boolean
  disabledAgents: readonly string[]
  agents: readonly DashboardAgentOption[]
  machineStatuses: readonly AccountMachineStatus[]
  onlineCount: number
  refreshing: boolean
  now: number
  onRefresh: () => void
  onSignIn: () => void
  isDefault: boolean
  onMakeDefault: () => void
  onRemove: () => void
  onTogglePaused: (paused: boolean) => void
  onToggleAgent: (agentId: string, disabled: boolean) => void
  swiftStyle?: ComponentProps<typeof Swift.List>['swiftStyle']
}) {
  const status = STATUS[paused ? 'paused' : account.status] ?? STATUS.unknown
  const reason = accountReason(account, paused, now)
  const quota = usage(account)
  const disabledSet = new Set(disabledAgents.map(normalizeAgentId))
  return (
    <Swift.List listStyle="insetGrouped" style={{ flex: 1 }} swiftStyle={swiftStyle} testID="next-account-detail">
      {accountNeedsSignIn(account, machineStatuses) ? (
        <Swift.Section footer="Signed out. Sign in again to use it on all your Macs.">
          <Swift.Button label="Sign in" onPress={onSignIn} />
        </Swift.Section>
      ) : null}
      <Swift.Section>
        <Swift.LabeledContent label="Status" value={reason ?? status.label} />
        {account.identity?.email ? <Swift.LabeledContent label="Email" value={account.identity.email} /> : null}
        {quota ? <Swift.LabeledContent label="Quota" value={usageLine(quota.label, quota, now)} swiftStyle={{ monospacedDigit: true }} /> : null}
        {quota?.hour ? <Swift.LabeledContent label="5h window" value={hourLine(quota.hour, now)} swiftStyle={{ monospacedDigit: true }} /> : null}
        <Swift.Toggle
          label="Let agents pick it"
          isOn={!paused}
          swiftStyle={{ disabled: onlineCount === 0 }}
          onIsOnChange={(on) => onTogglePaused(!on)}
        />
        {isDefault
          ? <Swift.LabeledContent label={defaultTitle(account)} value="Yes" />
          : <Swift.Button label="Make default" onPress={onMakeDefault} />}
        <Swift.Button
          label={refreshing ? 'Refreshing usage…' : 'Refresh usage'}
          swiftStyle={refreshing ? { disabled: true } : undefined}
          onPress={onRefresh}
        />
      </Swift.Section>

      <Swift.Section
        title="Agents"
        footer={AGENT_ACCESS}
      >
        {agents.length === 0 ? (
          <Swift.Text text="No agents configured yet" swiftStyle={{ foregroundColor: 'secondary' }} />
        ) : (
          agents.map((agent) => {
            const disabled = disabledSet.has(agent.id)
            return (
              <Swift.Toggle
                key={agent.id}
                testID={`account-agent-toggle-${agent.id}`}
                label={agent.label}
                isOn={!disabled}
                swiftStyle={{ disabled: onlineCount === 0 }}
                onIsOnChange={(enabled) => onToggleAgent(agent.id, !enabled)}
              />
            )
          })
        )}
      </Swift.Section>

      {machineStatuses.length > 0 ? (
        <Swift.Section title="Machines">
          {machineStatuses.map((entry) => {
            const info = MACHINE_STATE_NATIVE[entry.state]
            return (
              <Swift.HStack key={entry.machineId} spacing={8}>
                <Swift.Text text={entry.label} />
                <Swift.Spacer />
                <Swift.Image systemName={info.icon} swiftStyle={{ font: 'footnote', foregroundColor: info.color }} />
                <Swift.Text text={info.label} swiftStyle={{ font: 'subheadline', foregroundColor: info.color }} />
              </Swift.HStack>
            )
          })}
        </Swift.Section>
      ) : null}
      <Swift.Section>
        <Swift.Button label="Remove account" buttonRole="destructive" onPress={onRemove} />
      </Swift.Section>
    </Swift.List>
  )
}

function machineResources(machine: OverviewMachine, points: readonly MachineResourceSample[], clock: number) {
  const latest = points.at(-1)
  const now = Math.max(clock, latest?.at_ms ?? clock)
  const diskIdentity = points.findLast((point) => point.work_disk_is_home != null)?.work_disk_is_home
  const fresh = machine.online && (machine.sampledAtMs == null || now - machine.sampledAtMs <= 90_000)
  const current = fresh && latest && latest.at_ms >= (machine.sampledAtMs ?? now) ? latest : undefined
  const cpu = current?.cpu_busy_percent ?? (machine.cpuIdlePercent == null ? null : 100 - machine.cpuIdlePercent)
  const disk = current?.disk_free_bytes ?? machine.diskFreeBytes
  return {
    now,
    points,
    diskIdentity,
    values: {
      cpu_busy_percent: fresh ? cpu : null,
      memory_available_bytes: fresh ? current?.memory_available_bytes ?? machine.memoryAvailableBytes : null,
      disk_free_bytes: fresh ? disk : null,
      home_disk_free_bytes: fresh ? current?.home_disk_free_bytes ?? (diskIdentity === true ? disk : machine.homeDiskFreeBytes) : null,
    },
  }
}

function MachineDetail({ machine, points, reading, harnesses, swiftStyle, onSessions }: {
  machine: OverviewMachine
  points: readonly MachineResourceSample[]
  reading: boolean
  harnesses: readonly HarnessVersionRow[]
  swiftStyle?: ComponentProps<typeof Swift.List>['swiftStyle']
  onSessions?: () => void
}) {
  const router = useRouter()
  const { openScreen } = useFloatingPip()
  const selectMachineRow = useCallback(
    (rows: ReturnType<typeof useTeamMachineMachineRows>) =>
      rows.find((candidate) => candidate.machine_id === machine.machineId),
    [machine.machineId],
  )
  const row = useTeamMachineMachineRowsSelector(selectMachineRow)
  const focused = useIsFocused()
  const clock = useNowTick(30_000, focused)
  const { now, diskIdentity, values } = machineResources(machine, points, clock)
  const changes = useMachineChanges(machine.machineId)
  const { version } = changes
  const workload = machineWorkload(row, now, diskIdentity == null)
  return (
    <Swift.List listStyle="insetGrouped" style={{ flex: 1 }} swiftStyle={swiftStyle} testID="next-machine-detail">
      <Swift.Section>
        <Swift.LabeledContent
          label="Status"
          systemImage={machine.online ? 'checkmark.circle.fill' : 'moon.zzz'}
          value={machine.online ? 'Online' : 'Offline'}
        />
        <Swift.LabeledContent label="Role" systemImage="server.rack" value={machine.role === 'self' ? 'This daemon' : 'Peer'} />
        {/* opens Chats filtered to this machine. a plain button hit-tests only what
            its label draws, so the label's shape gives the spacer's gap to the tap. */}
        <Swift.Button
          swiftStyle={TILE_BUTTON}
          onPress={() => {
            requestMachineChats(machine.machineId)
            if (onSessions) onSessions()
            else router.dismissAll()
            showShellChats()
          }}
        >
          <Swift.HStack swiftStyle={ROW_SHAPE}>
            <Swift.Label label="Sessions" systemImage="terminal" />
            <Swift.Spacer />
            <Swift.Text text={machineSessionCountLabel(machine)} swiftStyle={{ foregroundColor: 'secondary' }} />
            <Swift.Image systemName="chevron.right" swiftStyle={{ foregroundColor: 'secondary', font: 'footnote' }} />
          </Swift.HStack>
        </Swift.Button>
      </Swift.Section>
      <Swift.Section>
        <Swift.LabeledContent label="Name" value={machine.label} />
        <Swift.Button label="Rename" onPress={() => changes.rename(machine.label)} />
        <Swift.LabeledContent label="Team Machine" value={versionText(version)} />
        {version.state === 'behind' ? (
          <Swift.Button label="Update" swiftStyle={machine.online ? undefined : { disabled: true }} onPress={() => changes.update()} />
        ) : null}
      </Swift.Section>
      {/* apple screen sharing reached across the tailnet by the machine's name. */}
      <Swift.Section>
        <Swift.Button label="Show Screen" systemImage="display" onPress={() => openScreen(machine.label)} />
      </Swift.Section>
      <Swift.Section title="Resources">
        <MachineResourceChart points={points} reading={reading} now={now} values={values} separateDisks={diskIdentity === false} />
        <Swift.LabeledContent
          label="Battery"
          systemImage="battery.75percent"
          value={machine.batteryPercent == null ? 'Unavailable' : `${machine.batteryPercent}%`}
        />
        {machine.batteryPercent == null ? null : (
          <Swift.Gauge value={machine.batteryPercent} in={[0, 100]} swiftStyle={{ gaugeStyle: 'linearCapacity' }} />
        )}
      </Swift.Section>
      {harnesses.length ? (
        <Swift.Section title="Harnesses">
          {harnesses.map((harness) => (
            <Swift.LabeledContent
              key={harness.name}
              label={harness.name}
              value={harness.installed ? harness.version || 'Installed' : 'Not installed'}
            />
          ))}
        </Swift.Section>
      ) : null}
      {workload.length ? (
        <Swift.Section title="Workload">
          {workload.map(([label, value]) => (
            <Swift.LabeledContent key={label} label={label} value={value} />
          ))}
        </Swift.Section>
      ) : null}
    </Swift.List>
  )
}
