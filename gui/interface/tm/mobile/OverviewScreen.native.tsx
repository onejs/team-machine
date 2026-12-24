import {
  handleMobileVoiceAgentTap,
  revertMobileVoiceAgentDoubleTap,
} from '../mobileVoiceActivity'
import { openMultipleQuickDictation, openQuickDictation, QuickDictationHost } from './QuickDictationBar.native'
import { EVERYONE, openPeopleSheet } from '../access/PeopleSheet'
import { getComposerDraft, stashComposerDraft } from '../composerDrafts'
import { showToast } from '~/interface/platform/toast'
import {
  beginReparentSession,
  cancelReparentSession,
  getMultipleSessions,
  getPendingReparent,
  removeMultipleSession,
  setMultipleSelectionEnabled,
  takeMultipleMention,
} from './multiSelection'
import { One, Stack, systemColor, useIsFocused, useRouter, useSystemScheme, style, type StackScreenOptions } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { Skinned } from 'one/skin'
import { ChromeDockShell } from '~/interface/skins/ChromeBezelOverlay'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import { useAppSkinGround, useAppSkinId } from '~/interface/skins/skinPref'
import { RETRO_HEADER_OPTIONS, RETRO_NAV_CONTROL_SIZE, RetroBarTitle } from '../RetroTimelineChrome'
import { HeaderKey, headerKeyItem, headerKeyItems } from '../HeaderKey.native'
import { memo, startTransition, useDeferredValue, useCallback, useContext, useEffect, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState, type ComponentProps, type ReactNode, type RefObject } from 'react'
import { hideLaunchSplash } from '~/features/tm/launchSplash'
import { connectionConfig } from '~/features/tm/connectionConfig'
import { connectionScopeWarning } from '~/features/tm/connectionProfile'
import { platformDefaultTeamMachineUrl } from '~/features/tm/connectionDefaultUrl'
import { resetLocalState } from '~/features/tm/zero/resetLocalState'
import { reloadApp } from '~/interface/platform/reloadApp'
import { shellHeaderMenu, type ShellMenu } from './next/shellMenu'
import type { ShellSelectionActions } from './next/shellSelectionActions'
import { Alert } from '~/interface/platform/alert'
import { ChatsTabActive } from './next/shellListMargin'
import {
  useTeamMachineBoardState,
  useTeamMachineBoardRowReader,
  useTeamMachineCommands,
  useTeamMachineConnected,
  useTeamMachineConnection,
  useTeamMachineOnboardingSyncLoaded,
} from '~/features/tm/store'
import { spawnIntentForSession } from '~/features/tm/spawnModel'
import {
  cloudSyncPresentation,
  useCloudTransportStatus,
} from '~/features/tm/cloud/useCloudTransportStatus'
import { useSession } from '~/features/session/useSession'
import {
  cancelScrollUpdate,
  coalesceBackgroundRosterWakes,
  deferWhileScrolling,
} from '~/features/tm/zero/scrollUpdates'
import { useTaskAssignments } from '~/features/tasks/useTasks'
import {
  useConformanceScenario,
} from '~/features/tm/conformanceScenarioContext'
import { preloadMachineConfigCatalogRow, useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import { LaunchSheetPortal, type LaunchSheetPortalHandle, type LaunchSheetRequest } from '~/screens/launch/LaunchSheetHost'
import { OwnerStatusSheet } from './OwnerStatusSheet.native'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import logo from '../../../assets/ios.xcassets/TeamMachineLogo.imageset/logo-tm.png?url'
import { emptyBoardProjects, spawnTargetsForRows, useSpawnMenuItemsForRows } from './useSpawnMenuItems'
import {
  OVERVIEW_ALL_ID,
  buildOverview,
  isActiveOverviewCard,
  filterOverview,
  resolveOverviewComposerTarget,
  type OverviewCard,
  type OverviewCardMarks,
} from '../overviewModel'
import { setOverviewSort, useOverviewSort } from './overviewSortPref'
import {
  seedSessionViewCursors,
  useSessionViewCursors,
} from './sessionViewCursor'
import { OverviewWorkspaceFilterButton } from './OverviewFilterBar'
import { SavedSheet } from './SavedSheet.native'
import {
  FocusedChatDetail,
  focusedChatBarStyle,
  focusedChatToolbar,
  useFocusedChatController,
} from './next/FocusedChatColumn.native'
import { ClockScope, useClockScope, useNowTick } from '../useNowTick'
import { OverviewGrid } from '../OverviewGrid'
import { usePipOverlayModal } from '../SharedMobileComposer'
import { useStaffedLanes } from '../useStaffedLanes'
import { SlotsSheet } from './next/SlotsSheet.native'
import { FEED_CARD_ROW_HEIGHT, FeedCardRow } from './next/FeedList.native'
import { FleetSheet } from './overview/FleetSheet.native'
import { FLEET_PANELS, type FleetPanel } from './overview/fleetMenu'
import { OverviewSidebarRowsContext } from '../OverviewAdminRow'
import { ConnectSheet, type ConnectSheetMode } from './ConnectSheet'
import { OnboardingFlow, type OnboardingStage } from '~/screens/onboarding/OnboardingFlow.native'
import { completeOnboarding, isOnboardingReady, useOnboarding } from '~/features/onboarding/onboardingModel'
import { useSharedLinks } from '~/features/tm/access/links'
import { slotRule } from '~/features/tasks/taskSlots'
import { isFinishedTask } from '~/features/tasks/taskView'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { hasTerminal, isLive, isStopping, isTerminalOnly, isWorker, SESSION_STOPPING } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { pullHttpPullTransports, useQuery } from '~/features/tm/zeroClient'
import { mobileParkedSessionRoster } from '~/features/tm/data/session/queries'
import { sessionDisplaySlug } from '../workspaceModel'
import { descendantSessionIds, machineMoveTargets, organizeCandidateTargets } from './sessionPlacementTargets'
import { openMobileIssueReporter } from './mobileDiagnostics'
import {
  sessionMenuActions,
  stopSessionWithFeedback,
  confirmCloseSession,
  type CloseDecision,
} from '../sessionMenuActions'
import { useBoardCards } from './useBoardCards'
import { sameOverviewRosterStructure, sameOverviewTaskAssignments } from './overviewRosterStructure'
import { overviewFollowTarget, useOverviewFollow } from './overviewFollow'
import { useLatestRef, useStableCallback } from '../useStableCallback'
import {
  setMobileOverviewSelectedSessionId,
  useMobileOverviewSelectedSessionId,
  isRestoringMobileOverviewSession,
  useSkipWideAutoSelect,
} from './overviewSelection'
import { chatHistoryBackPast} from './mobileChatHistory'
import {
  consumeMobileChatOpenRequest,
  mobileChatOpenRequestAction,
  rejectMobileChatOpenRequest,
  useMobileChatOpenRequest,
  type MobileChatOpenRequest,
} from './mobileChatOpenIntent'
import { openMobileChat } from './openMobileChat'
import { useCoverDisplay, useFoldable } from './coverDisplay'
import { showFeedPanel } from './next/feedPanelState'
import { isFocusedShellWide, openFocusedChat, selectFocusedChat, setListOverChat, useFocusedChat } from './next/openFocusedChat'
import { clearMobileNewChatRequest, useMobileNewChatRequest, type MobileNewChatRequest } from './mobileNewChatRequest'
import { requestComposerFocus } from '../composerFocus'
import { overviewRowTitleToggleLabel, toggleOverviewRowTitle, useOverviewRowTitle } from '../overviewTitlePref'
import { presentOtaChangelog, triggerOtaCheck, useOtaUpdateState } from '~/interface/platform/ota-update-notification'
import { otaOutcomeMessage } from '~/interface/platform/ota-update-orchestrator'
import { OverviewMoreMenu } from './overview/OverviewMoreMenu'
import { useOverviewBoardFilters, useOverviewFilterSelection } from './overview/useOverviewBoardFilters'
import { useHeldValue, useStableBySignature, useStableMenuActions, useStableValue } from './useStableMenuActions'
import { registerMachineChatFilter } from './machineChatFilter'
import { useFloatingPip } from '../FloatingPip'
import { useOverviewAgentPresentations } from './overview/useOverviewAgentPresentations'
import { useOverviewTerminalSurface } from './overview/useOverviewTerminalSurface'
import { hideMiniToast, showMiniToast } from './MiniToast'
import { sessionCloseReasonAction } from './sessionCloseReason'
import { AgentPauseProvider } from '../agentPause'
import { closeFailedPendingSessionLaunch, startPendingSessionLaunch, usePendingHandoff, usePendingSessionLaunch, usePendingSessionLaunches, type PendingCheckout, type RunPendingLaunch } from '~/features/tm/pendingSessionLaunch'
import {
  OVERVIEW_PANE_GROUND,
  CONNECT_MODES,
  type HandoffMode,
  type SiblingSheetMode,
  type SpawnTarget,
} from './overview/constants'
import { column, fill, row, textSize } from '~/interface/layout'
import { BarInsets } from './overview/BarInsets.native'
import { setStoredDemoLaunch, storedDemoLaunch } from '~/features/tm/demoLaunchFlag'
import { AwayFromHomeSheet, awayFromHomeOffered, markAwayFromHomeOffered } from './overview/AwayFromHomeSheet.native'
import { classifyEndpoint } from '../endpointDisplay'
import { useNeedsAttention } from '../useNeedsAttention'
const boardBars = style(column, fill)

const cloudStatusPill = style(row, {
  position: 'absolute',
  right: 12,
  zIndex: 20,
  height: 25,
  paddingLeft: 'var(--c-space-2-5)',
  paddingRight: 'var(--c-space-2-5)',
  gap: 'var(--c-space-1-5)',
  alignItems: 'center',
  borderRadius: 999,
  backgroundColor: 'var(--color3)',
})

const cloudDot = style(column, { width: 6, height: 6, borderRadius: 999 })

const logoUpdateDot = style(column, {
  position: 'absolute',
  top: 7.5,
  right: 6.5,
  width: 5,
  height: 5,
  borderRadius: 2.5,
  backgroundColor: 'var(--color9)',
})

const logoOfflineDot = style(logoUpdateDot, { backgroundColor: systemColor.systemRed })

const inlineLogoUpdateDot = style(logoUpdateDot, {
  top: 7,
  right: -3,
  width: 6,
  height: 6,
  borderRadius: 3,
})

const inlineLogoOfflineDot = style(inlineLogoUpdateDot, { backgroundColor: systemColor.systemRed })

// the split view needs the window’s unclipped safe area for its native bars.
const overviewScreen = style(column, fill)

const cloudPillText = style(textSize[2], { color: 'var(--color11)', fontWeight: '700' })

const demoModeBannerWrap = style(row, {
  position: 'absolute',
  left: 12,
  right: 12,
  zIndex: 25,
  justifyContent: 'center',
  pointerEvents: 'none',
})

const demoModeBanner = style(row, {
  pointerEvents: 'auto',
  alignItems: 'center',
  gap: 10,
  paddingLeft: 14,
  paddingRight: 8,
  paddingTop: 6,
  paddingBottom: 6,
  borderRadius: 999,
  backgroundColor: systemColor.secondarySystemGroupedBackground,
  borderWidth: 0.5,
  borderStyle: 'solid',
  borderColor: systemColor.separator,
})

const demoModeLabel = style(textSize[2], {
  fontSize: 13,
  lineHeight: '18px',
  fontWeight: '600',
  color: systemColor.secondaryLabel,
})

// Explore Demo reloads into the store's demo fixture, so the choice holds for this launch.
const demoMode = storedDemoLaunch()

// one empty list for the board's stuck rows while only active rows show.
const NO_CARDS: OverviewCard[] = []
const CHATS_LIST_EDGES = { bottom: 'hidden' } as const
const NO_SESSION_ROWS: SessionRow[] = []
const NO_MENU_ACTIONS: never[] = []

function useHeldOverviewBuild(
  active: boolean,
  args: readonly unknown[],
  build: () => OverviewCard[],
): OverviewCard[] | null {
  return (
    useHeldValue<{ args: readonly unknown[]; cards: OverviewCard[] } | null>(
      (previous) => {
        if (!active) return previous ?? null
        if (previous && args.every((value, index) => Object.is(value, previous.args[index]))) {
          return previous
        }
        return { args, cards: build() }
      },
      [active, ...args],
    )?.cards ?? null
  )
}

type OverviewLiveData = NonNullable<ReturnType<typeof useTeamMachineBoardState>> & {
  tasks: ReturnType<typeof useTaskAssignments>
}

export const OVERVIEW_HEADER_OPTIONS = {
  headerTitle: '',
  headerLargeTitleEnabled: false,
  headerTransparent: true,
  headerShadowVisible: false,
} satisfies StackScreenOptions

type OverviewScreenProps = {
  // the shell's split view shows the chat beside the list.
  wide: boolean
  // the shell's split view shows a detail column.
  detailShown: boolean
  windowTopInset: number
  // the dock sheet and its bar cover this much above the safe area
  dockInset: number
  // the shell's tab bar holds new chat on a phone; the list hands it the action.
  newChatAction: RefObject<(() => void) | null>
  // the shell's bar over the tabs draws the list's more menu on a phone.
  onShellMenu: (menu: ShellMenu) => void
  onSelectionActions: (actions: ShellSelectionActions) => void
  onOnboardingChange: (visible: boolean) => void
  // the feed row's last card opens the whole feed, where the window has a place for it
  onOpenFeed: (() => void) | undefined
}

export const OverviewScreen = memo(function OverviewScreen(props: OverviewScreenProps) {
  const conformanceScenario = useConformanceScenario()
  const routeFocused = useIsFocused()
  const chatsTabActive = useContext(ChatsTabActive)
  const isFocused = routeFocused && chatsTabActive
  const pipCovering = usePipOverlayModal(isFocused && !props.wide && !props.detailShown)
  const boardFocused = isFocused && !pipCovering
  useEffect(() => {
    if (!chatsTabActive) return
    setMultipleSelectionEnabled(true)
    return () => setMultipleSelectionEnabled(false)
  }, [chatsTabActive])
  const [boardSeeded, setBoardSeeded] = useState(false)
  const [focusActive, setFocusActive] = useState(boardFocused)
  useEffect(() => {
    if (!boardFocused) {
      setFocusActive(false)
      return
    }
    let cancelled = false
    const activate = () => {
      if (!cancelled) setFocusActive(true)
    }
    if (deferWhileScrolling(activate)) {
      return () => {
        cancelled = true
        cancelScrollUpdate(activate)
      }
    }
    const frame = requestAnimationFrame(() => {
      if (cancelled) return
      if (!deferWhileScrolling(activate)) activate()
    })
    return () => {
      cancelled = true
      cancelAnimationFrame(frame)
      cancelScrollUpdate(activate)
    }
  }, [boardFocused])
  const boardVisible = (boardFocused && focusActive) || props.detailShown
  const clocks = useClockScope(boardVisible)
  const boardActive = boardVisible || !boardSeeded
  const liveActive = boardActive || !!conformanceScenario?.drive
  useLayoutEffect(() => {
    if (One.platform === 'ios' && isFocused && !props.detailShown && boardSeeded) {
      return coalesceBackgroundRosterWakes()
    }
  }, [boardSeeded, isFocused, props.detailShown])
  const markBoardSeeded = useCallback(() => {
    setBoardSeeded(true)
  }, [])
  return (
    <ClockScope value={clocks}>
      <OverviewScreenBody
        {...props}
        conformanceScenario={conformanceScenario}
        isFocused={isFocused}
        boardActive={boardActive}
        boardSeeded={boardSeeded}
        onBoardSeeded={markBoardSeeded}
        liveActive={liveActive}
      />
    </ClockScope>
  )
})

type OverviewScreenBodyProps = OverviewScreenProps & {
  conformanceScenario: ReturnType<typeof useConformanceScenario>
  isFocused: boolean
  boardActive: boolean
  boardSeeded: boolean
  onBoardSeeded: () => void
}

const OverviewScreenBody = memo(function OverviewScreenBody({
  liveActive,
  ...props
}: OverviewScreenBodyProps & { liveActive: boolean }) {
  const [searchText, setSearchText] = useState('')
  const deferredSearchText = useDeferredValue(searchText)
  const [activeOnly, setActiveOnly] = useState(false)
  const [following, setFollowing] = useState(false)
  const sortMode = useOverviewSort()
  const keepQueries = One.platform === 'ios' || liveActive
  const tasks = useTaskAssignments(keepQueries, sameOverviewTaskAssignments)
  const slotLeadSlugs = useMemo(() => {
    const slugs = new Set<string>()
    for (const task of tasks.rows) {
      const rule = slotRule(task)
      if (rule && !isFinishedTask(task.status)) slugs.add(rule.lead)
    }
    return slugs
  }, [tasks.rows])
  const machineConfigCatalogs = useMachineConfigCatalogGlobals(keepQueries)
  const search = !!deferredSearchText.trim()
  const sameStructure = useMemo(() => {
    const options = { activeOnly, following, search, slotLeadSlugs }
    return (previous: Parameters<typeof sameOverviewRosterStructure>[0], next: typeof previous) =>
      sameOverviewRosterStructure(previous, next, options)
  }, [activeOnly, following, search, slotLeadSlugs])
  const board = useTeamMachineBoardState(liveActive, sameStructure, sortMode)
  const liveData = useHeldValue<OverviewLiveData | null>(
    (previous) => {
      if (!board) return previous ?? null
      const stableTasks =
        tasks.rows.length === 0 && tasks.result.type !== 'complete' && previous?.tasks.rows.length
          ? previous.tasks
          : tasks
      if (
        previous &&
        previous.tasks === stableTasks &&
        previous.sessionsRead === board.sessionsRead &&
        previous.defaultChat === board.defaultChat &&
        previous.sessions === board.sessions &&
        previous.overviewRows === board.overviewRows
      ) {
        return previous
      }
      return { ...board, tasks: stableTasks }
    },
    [board, tasks],
  )
  return liveData ? (
    <OverviewScreenContent
      {...props}
      liveData={liveData}
      searchText={searchText}
      setSearchText={setSearchText}
      deferredSearchText={deferredSearchText}
      activeOnly={activeOnly}
      setActiveOnly={setActiveOnly}
      following={following}
      setFollowing={setFollowing}
      sortMode={sortMode}
      machineConfigCatalogs={machineConfigCatalogs}
    />
  ) : null
})

const OverviewScreenContent = memo(function OverviewScreenContent({
  wide,
  detailShown,
  windowTopInset,
  dockInset,
  newChatAction,
  onShellMenu,
  onSelectionActions,
  onOnboardingChange,
  onOpenFeed,
  conformanceScenario,
  isFocused,
  boardActive,
  boardSeeded,
  onBoardSeeded,
  liveData,
  searchText,
  setSearchText,
  deferredSearchText,
  activeOnly,
  setActiveOnly,
  following,
  setFollowing,
  sortMode,
  machineConfigCatalogs,
}: OverviewScreenBodyProps & {
  liveData: OverviewLiveData
  searchText: string
  setSearchText: (text: string) => void
  deferredSearchText: string
  activeOnly: boolean
  setActiveOnly: React.Dispatch<React.SetStateAction<boolean>>
  following: boolean
  setFollowing: (enabled: boolean) => void
  sortMode: ReturnType<typeof useOverviewSort>
  machineConfigCatalogs: ReturnType<typeof useMachineConfigCatalogGlobals>
}) {
  const headerSearch: NonNullable<NonNullable<StackScreenOptions['headerSearchBarOptions']>['ref']> = useRef(null)
  const [headerSearchActive, setHeaderSearchActive] = useState(false)
  const handleHeaderSearchFocus = useStableCallback(() => {
    setHeaderSearchActive(true)
    headerSearch.current?.setText(searchText)
  })
  const handleHeaderSearchEnd = useStableCallback(() => setHeaderSearchActive(false))
  // a keyed skin's bar keeps search behind a key and opens the field under the bar
  const [keyedSearchOpen, setKeyedSearchOpen] = useState(false)
  const closeHeaderSearch = useCallback(() => {
    setHeaderSearchActive(false)
    setKeyedSearchOpen(false)
    setSearchText('')
  }, [setSearchText])
  const {
    sessionsRead,
    defaultChat,
    sessions,
    overviewRows,
    tasks,
  } = liveData
  const commands = useTeamMachineCommands()
  const connected = useTeamMachineConnected()
  const onboardingSyncLoaded = useTeamMachineOnboardingSyncLoaded()
  const readBoardRows = useTeamMachineBoardRowReader()
  const { openCloseReason, openTask } = useFloatingPip()
  const connectionState = useTeamMachineConnection()
  const cloudTransport = useCloudTransportStatus()
  const connection = connectionState.connection
  const router = useRouter()
  // the chat the wide shell shows beside the list.
  const wideChat = useFocusedChat()

  const needsOverviewTick =
    boardActive &&
    (sessions.recentExitedRows.length > 0 ||
      sessions.liveRows.some(isStopping))
  const nowTick = useNowTick(30_000, needsOverviewTick)
  const { sessionRows, projectRows, worktreeRows, machineRows } = overviewRows
  const sessionById = useHeldValue<{ rows: readonly SessionRow[]; map: Map<string, SessionRow> }>(
    (previous) => {
      if (previous && previous.rows === sessionRows) return previous
      if (previous && !boardActive && !conformanceScenario?.drive) return previous
      return {
        rows: sessionRows,
        map: new Map(sessionRows.map((session) => [session.id, session])),
      }
    },
    [boardActive, conformanceScenario?.drive, sessionRows],
  ).map
  const nativeConformancePresentation = useRef<string | undefined>(undefined)
  useEffect(() => {
    if (!conformanceScenario?.drive) return
    if (nativeConformancePresentation.current === conformanceScenario.id) return
    const state = conformanceScenario.drive.scenarioState
    if (state === 'issue-reporter-b11-action-sheet-over-overview') {
      nativeConformancePresentation.current = conformanceScenario.id
      openMobileIssueReporter(
        { sessionById, defaultChat, sessionsRead },
        connectionState.readDiagnostics(),
        undefined,
      )
    } else if (state === 'issue-reporter-b11-logs-copied-alert') {
      nativeConformancePresentation.current = conformanceScenario.id
      Alert.alert('Logs copied', 'Paste them into the issue thread or email.')
    } else if (state === 'issue-reporter-b11-mail-did-not-open-alert') {
      nativeConformancePresentation.current = conformanceScenario.id
      Alert.alert('Mail did not open', 'The logs were copied instead.')
    } else if (state === 'overview-o07-error-alert-over-retained-grid') {
      nativeConformancePresentation.current = conformanceScenario.id
      Alert.alert('Refresh failed', 'The retained session grid is still available.')
    } else if (state === 'overview-o12-destructive-alert') {
      nativeConformancePresentation.current = conformanceScenario.id
      Alert.alert('Close session?', 'Conformance session will stop and leave the active overview.', [
        { text: 'Cancel', style: 'cancel' },
        { text: 'Close Session', style: 'destructive' },
      ])
    } else if (state === 'overview-o14-disconnected-alert') {
      nativeConformancePresentation.current = conformanceScenario.id
      Alert.alert('Connect to a daemon first', 'No daemon connection is available.', [
        { text: 'Open Settings' },
        { text: 'Cancel', style: 'cancel' },
      ])
    } else if (state === 'overview-o14-spawn-error') {
      nativeConformancePresentation.current = conformanceScenario.id
      Alert.alert('Could not open new chat', 'The deterministic spawn request failed.')
    }
  }, [
    conformanceScenario,
    connectionState,
    defaultChat,
    sessionById,
    sessionsRead,
  ])

  const [connectOpen, setConnectOpen] = useState(false)
  const [connectMode, setConnectMode] = useState<ConnectSheetMode>('manual')
  const [ownerStatusOpen, setOwnerStatusOpen] = useState(false)
  const [savedOpen, setSavedOpen] = useState(false)
  const openSaved = useCallback(() => {
    void One.Haptics.selection()
    setSavedOpen(true)
  }, [])
  const [filter, setFilter] = useState<string>(OVERVIEW_ALL_ID)
  const filterSelection = useOverviewFilterSelection()
  const {
    selectedMachineIds,
    setSelectedMachineIds,
    selectedCompany,
    setSelectedCompany,
    selectedModel,
    setSelectedModel,
    selectedAccount,
    setSelectedAccount,
  } = filterSelection
  useEffect(() => {
    const state = conformanceScenario?.drive?.scenarioState
    if (!state?.startsWith('overview-')) return
    setSelectedMachineIds([])
    setSelectedCompany('all')
    setSelectedModel('all')
    setSelectedAccount('all')
    if (state === 'overview-o02-workspace-empty') {
      setFilter('conformance-empty-workspace')
      setActiveOnly(false)
    } else if (state === 'overview-o02-idle-filtered-empty') {
      setFilter(OVERVIEW_ALL_ID)
      setActiveOnly(true)
    } else {
      setFilter(OVERVIEW_ALL_ID)
      setActiveOnly(false)
    }
  }, [conformanceScenario?.drive?.scenarioState])
  // the composer's target: undefined = the default chat (default), or a session id
  // selected by tapping a card header.
  const selectedId = useMobileOverviewSelectedSessionId()
  // read only from async spawn callbacks, never during render (see useLatestRef).
  const selectedIdRef = useLatestRef(selectedId)
  const [centerSessionRequest, setCenterSessionRequest] = useState<{
    sessionId: string
    token: number
  }>()
  const centerSessionInBoard = useCallback((sessionId: string) => {
    setFilter(OVERVIEW_ALL_ID)
    setActiveOnly(false)
    setSelectedMachineIds([])
    setCenterSessionRequest((current) => ({
      sessionId,
      token: (current?.token ?? 0) + 1,
    }))
  }, [setActiveOnly, setSelectedMachineIds])
  const mobileChatOpenRequest = useMobileChatOpenRequest()
  // The board intentionally omits exited sessions, but notifications, tasks,
  // inbox items, and shares must still open their historical chat. While a
  // consumed intent is pending, key this unfiltered read to the REQUEST rather
  // than selection: selection can be cleared while Overview is unfocused during
  // navigation, but the request must still reach an apply or reject decision.
  // Skip the unfiltered by-id Zero subscription whenever the target is already
  // present in the live roster (and not restoring) so default chat updates do
  // not re-render the Chats screen during scroll.
  const selectedSessionLookupId = mobileChatOpenRequest?.sessionId ?? selectedId ?? defaultChat.sessionId
  const needsByIdSessionLookup = Boolean(
    selectedSessionLookupId &&
    (boardActive || mobileChatOpenRequest) &&
    (!sessionById.has(selectedSessionLookupId) ||
      (selectedSessionLookupId === selectedId && isRestoringMobileOverviewSession(selectedId)))
  )
  const selectedSessionQuery = useSession(needsByIdSessionLookup ? selectedSessionLookupId : undefined)
  const appliedMobileChatOpenRequestRef = useRef<MobileChatOpenRequest | undefined>(undefined)
  const [pendingMobileChatRevealToken, setPendingMobileChatRevealToken] = useState<number>()

  const launchSheetRef = useRef<LaunchSheetPortalHandle>(null)
  const pendingSessionLaunch = usePendingSessionLaunch(selectedId)
  const handoffSuccessorId = usePendingHandoff(selectedId)?.successorId
  useEffect(() => {
    if (handoffSuccessorId) setMobileOverviewSelectedSessionId(handoffSuccessorId)
  }, [handoffSuccessorId])

  // board sort (More menu → Sort): 'created' (stable default) or 'updated' (recency).
  // persisted per device; passed to buildOverview for the seed order and to the grid
  // as orderResetKey so changing it actually re-seeds the held slot order.
  const sessionViewCursor = useSessionViewCursors(boardActive)
  // Keep the shared recent-session window intact for inbox and diff metadata.
  // Only the overview drops closed rows after the owner has had time to see the
  // close complete, and caps the band so a burst of exits cannot bury live work.
  // A session the user closed never lands here: its row is `stopping` until the
  // daemon deletes it.
  const overviewRecentExitedRows = useHeldValue<readonly SessionRow[]>(
    (previous) => {
      if (previous && !boardActive) return previous
      if (sessions.recentExitedRows.length === 0) return NO_SESSION_ROWS
      const cutoff = nowTick - 15 * 60 * 1000
      const out: SessionRow[] = []
      for (const session of sessions.recentExitedRows) {
        if (Number(session.last_state_change_ms || session.exited_at_ms || session.started_at_ms || 0) >= cutoff) {
          out.push(session)
          if (out.length === 8) break
        }
      }
      if (!out.length) return NO_SESSION_ROWS
      if (previous && previous.length === out.length && out.every((row, i) => row === previous[i])) {
        return previous
      }
      return out
    },
    [boardActive, nowTick, sessions.recentExitedRows],
  )
  const [pendingCloseIds, setPendingCloseIds] = useState<ReadonlySet<string>>(new Set())
  const cancelClose = useRef(new Map<string, () => boolean>())
  const activeLiveRows = useHeldValue<{
    live: readonly SessionRow[]
    pending: ReadonlySet<string>
    rows: readonly SessionRow[]
  }>(
    (previous) => {
      if (previous && !boardActive) return previous
      if (previous && previous.live === sessions.liveRows && previous.pending === pendingCloseIds) {
        return previous
      }
      let hidden: Set<string> | undefined
      if (pendingCloseIds.size > 0) {
        hidden = new Set(pendingCloseIds)
        for (const id of pendingCloseIds) {
          for (const child of descendantSessionIds(id, sessions.liveRows)) hidden.add(child)
        }
      }
      const rows = sessions.liveRows.filter(
        (session) => session.state !== SESSION_STOPPING && (!hidden || !hidden.has(session.id)),
      )
      return { live: sessions.liveRows, pending: pendingCloseIds, rows }
    },
    [boardActive, pendingCloseIds, sessions.liveRows],
  ).rows
  const standingStatusCount = useMemo(
    () =>
      machineConfigCatalogs.rows.find((row) => row.fleet_configuration?.policies)
        ?.fleet_configuration?.policies?.standing.length ?? 0,
    [machineConfigCatalogs.rows],
  )
  const openOwnerStatus = useCallback(() => {
    setOwnerStatusOpen(true)
  }, [])
  const agentPresentations = useOverviewAgentPresentations(machineConfigCatalogs.rows)
  // parked agents keep their latest ended session on the board: ids from the
  // published catalogs, rows from the windowless parked roster query. an
  // agent with a live session shows that row, never its parked history.
  const parkedAgentIds = useMemo(() => {
    const ids = new Set<string>()
    for (const row of machineConfigCatalogs.rows) {
      for (const agent of row.agent_catalog.agents) {
        if (agent.presentation.parked) ids.add(agent.id)
      }
    }
    return [...ids]
  }, [machineConfigCatalogs.rows])
  const [parkedRoster] = useQuery(mobileParkedSessionRoster, { agents: parkedAgentIds }, { enabled: boardActive && parkedAgentIds.length > 0 })
  const parkedRows = useHeldValue<readonly SessionRow[]>(
    (previous) => {
      if (previous && !boardActive) return previous
      if (!parkedRoster?.length) return NO_SESSION_ROWS
      const liveAgents = new Set<string>()
      for (const session of sessions.liveRows) {
        const agent = session.agent?.trim()
        if (agent) liveAgents.add(agent)
      }
      const seen = new Set<string>()
      const rows: SessionRow[] = []
      for (const row of parkedRoster) {
        const session: SessionRow = row.metadata
        const agent = session.agent?.trim()
        if (!agent || seen.has(agent) || liveAgents.has(agent)) continue
        seen.add(agent)
        rows.push(session)
      }
      if (!rows.length) return NO_SESSION_ROWS
      if (previous && previous.length === rows.length && rows.every((row, i) => row === previous[i])) {
        return previous
      }
      return rows
    },
    [boardActive, parkedRoster, sessions.liveRows],
  )
  const parkedRowIds = useMemo(() => new Set(parkedRows.map((row) => row.id)), [parkedRows])
  const builtCards = useHeldOverviewBuild(
    boardActive,
    [
      activeLiveRows,
      projectRows,
      worktreeRows,
      machineRows,
      sortMode,
      tasks.rows,
      sessionViewCursor.cursors,
      agentPresentations,
    ],
    () =>
      buildOverview(
        activeLiveRows,
        projectRows,
        worktreeRows,
        machineRows,
        sortMode,
        tasks.rows,
        sessionViewCursor.cursors,
        'live',
        agentPresentations,
      ),
  )
  // a close that has not landed: the row still reads `stopping` a few seconds
  // after the stop wrote it.
  const stuckRows = useHeldValue<{ live: readonly SessionRow[]; now: number; rows: readonly SessionRow[] }>(
    (previous) => {
      if (!connected) return { live: sessions.liveRows, now: nowTick, rows: NO_SESSION_ROWS }
      if (previous && !boardActive) return previous
      if (previous && previous.live === sessions.liveRows && previous.now === nowTick) return previous
      const STUCK_GRACE_MS = 3000
      let matches: SessionRow[] | undefined
      for (const session of sessions.liveRows) {
        if (isStopping(session) && nowTick - Number(session.last_state_change_ms || 0) >= STUCK_GRACE_MS) {
          if (!matches) matches = []
          matches.push(session)
        }
      }
      const nextRows = matches ?? NO_SESSION_ROWS
      if (
        previous &&
        previous.rows.length === nextRows.length &&
        nextRows.every((row, i) => row === previous.rows[i])
      ) {
        return { live: sessions.liveRows, now: nowTick, rows: previous.rows }
      }
      return { live: sessions.liveRows, now: nowTick, rows: nextRows }
    },
    [boardActive, connected, nowTick, sessions.liveRows],
  ).rows
  const builtStuckCards = useHeldOverviewBuild(
    boardActive,
    [
      stuckRows,
      projectRows,
      worktreeRows,
      machineRows,
      sortMode,
      tasks.rows,
      sessionViewCursor.cursors,
      agentPresentations,
    ],
    () =>
      stuckRows.length === 0
        ? NO_CARDS
        : buildOverview(
            stuckRows,
            projectRows,
            worktreeRows,
            machineRows,
            sortMode,
            tasks.rows,
            sessionViewCursor.cursors,
            'all',
            agentPresentations,
            STUCK,
          ),
  )
  const builtRecentlyClosedCards = useHeldOverviewBuild(
    boardActive,
    [
      overviewRecentExitedRows,
      parkedRowIds,
      projectRows,
      worktreeRows,
      machineRows,
      sortMode,
      tasks.rows,
      sessionViewCursor.cursors,
      agentPresentations,
    ],
    () =>
      overviewRecentExitedRows.length === 0
        ? NO_CARDS
        : buildOverview(
            overviewRecentExitedRows.filter((row) => !parkedRowIds.has(row.id)),
            projectRows,
            worktreeRows,
            machineRows,
            sortMode,
            tasks.rows,
            sessionViewCursor.cursors,
            'all',
            agentPresentations,
          ),
  )
  const builtParkedCards = useHeldOverviewBuild(
    boardActive,
    [
      parkedRows,
      projectRows,
      worktreeRows,
      machineRows,
      sortMode,
      tasks.rows,
      sessionViewCursor.cursors,
      agentPresentations,
    ],
    () =>
      parkedRows.length === 0
        ? NO_CARDS
        : buildOverview(
            parkedRows,
            projectRows,
            worktreeRows,
            machineRows,
            sortMode,
            tasks.rows,
            sessionViewCursor.cursors,
            'all',
            agentPresentations,
            PARKED,
          ),
  )
  const cards = useBoardCards(builtCards)
  useEffect(() => {
    if (isFocused && !boardSeeded && (cards.length > 0 || sessions.result?.type === 'complete')) onBoardSeeded()
  }, [boardSeeded, cards.length, isFocused, onBoardSeeded, sessions.result?.type])
  const recentlyClosedCards = useBoardCards(builtRecentlyClosedCards)
  const stuckCards = useBoardCards(builtStuckCards)
  const parkedCards = useBoardCards(builtParkedCards)
  useEffect(() => {
    if (!sessionViewCursor.hydrated) return
    seedSessionViewCursors(cards)
  }, [cards, sessionViewCursor.hydrated])
  // what the board shows: all cards, or only active ones when "Active only" is on.
  // selection/composer-target logic below stays on the full `cards` set so the
  // active-only VIEW filter never drops the composer's current target.
  const displayCards = useMemo(
    () =>
      activeOnly
        ? [...cards.filter(isActiveOverviewCard), ...parkedCards]
        : parkedCards.length === 0
          ? cards
          : [...cards, ...parkedCards],
    [cards, parkedCards, activeOnly]
  )
  const { modelCompanies, sessionModels, sessionAccounts, workspaces, machineList, boardCards, toggleMachine } =
    useOverviewBoardFilters(displayCards, machineRows, filterSelection)
  // follow tours the visible chats; filters narrow the tour.
  const followCards = useMemo(
    () => (following ? filterOverview(boardCards, filter).filter((card) => card.session.harness !== 'shell') : NO_CARDS),
    [boardCards, filter, following],
  )
  const stopFollowing = useCallback(() => setFollowing(false), [setFollowing])
  const tourSelect = useOverviewFollow({
    enabled: following,
    cards: followCards,
    selectedId,
    select: setMobileOverviewSelectedSessionId,
    onInterrupt: stopFollowing,
  })
  // stable so the filter button does not re-render on each card tick.
  const toggleFollow = useStableCallback(() => {
    if (!following) {
      // turning it on jumps right away; the settle and dwell pace later moves.
      const nextFollowCards = filterOverview(boardCards, filter).filter((card) => card.session.harness !== 'shell')
      const target = overviewFollowTarget(nextFollowCards, selectedIdRef.current)
      if (target) tourSelect(target)
    }
    setFollowing(!following)
  })

  const status = connection.status
  const unpairedDefault = status === 'error' &&
    !connectionConfig.getBaseUrl() &&
    Boolean(connection.url) &&
    connection.url === platformDefaultTeamMachineUrl()
  const hasConfiguredConnection = (Boolean(connection.url.trim()) && !unpairedDefault) || cloudTransport.mode === 'edge'
  const isUnconfiguredStatus =
    (status as string) === 'unconfigured' ||
    (status === 'error' && (unpairedDefault || connection.error === 'no daemon configured')) ||
    (status === 'disconnected' && !hasConfiguredConnection)
  const unpaired =
    !conformanceScenario &&
    !demoMode &&
    status !== 'fixture' &&
    status !== 'live' &&
    sessions.rows.length === 0 &&
    !hasConfiguredConnection &&
    isUnconfiguredStatus
  const onboardingReady = isOnboardingReady({
    connectionStatus: status,
    syncConnected: connected,
    scopeWarning: connection.scopeWarning,
    loaded: onboardingSyncLoaded,
    hasParticipantScope: () => Boolean(connectionScopeWarning(connection.url)),
    isEmpty: sessionRows.length === 0 && projectRows.length === 0,
  })
  const settingUp = useOnboarding({
    ...onboardingReady,
    sessions: sessionRows,
    workspaces: projectRows.length,
  }) && !conformanceScenario && !demoMode
  // connect holds through pairing until the machine reports in
  const [onboardingStage, setOnboardingStage] = useState<OnboardingStage>()
  const pairingSettled = status === 'error' || (status === 'live' && sessionsRead !== 'loading')
  // someone who only opened an invitation has chats to see without a Mac of their own
  const sharedOnly = useSharedLinks().length > 0
  const nextOnboardingStage = unpaired && !sharedOnly ? 'connect'
    : settingUp ? 'setup'
    : onboardingStage === 'connect' && !pairingSettled ? 'connect'
    : undefined
  if (nextOnboardingStage !== onboardingStage) setOnboardingStage(nextOnboardingStage)
  const showOnboarding = !!nextOnboardingStage

  useLayoutEffect(() => {
    onOnboardingChange(showOnboarding)
    return () => onOnboardingChange(false)
  }, [onOnboardingChange, showOnboarding])

  // the first pairing from onboarding that lands on a home-network address offers remote access once.
  const [awayFromHomeOpen, setAwayFromHomeOpen] = useState(false)
  const onboardingSeenRef = useRef(false)
  useEffect(() => {
    if (showOnboarding) onboardingSeenRef.current = true
    if (!onboardingSeenRef.current || status !== 'live' || showOnboarding || awayFromHomeOffered()) return
    const host = connection.url.trim()
    if (classifyEndpoint(host) !== 'lan' && !/^https?:\/\/[^/:]+\.local(?::|\/|$)/i.test(host)) return
    markAwayFromHomeOffered()
    setAwayFromHomeOpen(true)
  }, [connection.url, showOnboarding, status])

  const enterDemoMode = useCallback(() => {
    setStoredDemoLaunch(true)
    void reloadApp()
  }, [])
  const exitDemoMode = useCallback(() => {
    void One.Haptics.selection()
    setStoredDemoLaunch(false)
    void reloadApp()
  }, [])
  const hideOnboardingSplash = useCallback(() => {
    hideLaunchSplash()
  }, [])

  const cloudPresentation = cloudSyncPresentation(cloudTransport)
  const reconnectMenuTitle = status === 'live' ? 'Refresh' : 'Reconnect'
  const rowTitle = useOverviewRowTitle()
  const reconnectMenuSubtitle = status === 'live' ? 'Reload sessions' : 'Try connecting again'
  const splashFrame = useRef(0)
  // leave the launch splash when the local list or its empty state has painted.
  const onBoardContentLayout = useCallback(() => {
    if (!isFocused) return
    cancelAnimationFrame(splashFrame.current)
    splashFrame.current = requestAnimationFrame(() => {
      splashFrame.current = requestAnimationFrame(hideLaunchSplash)
    })
  }, [isFocused])
  useEffect(() => () => cancelAnimationFrame(splashFrame.current), [])

  // the machine row names the exact default chat session.
  const defaultChatSessionId = defaultChat.enabled ? defaultChat.sessionId : undefined
  const pendingSessionResolved = !!(
    pendingSessionLaunch?.sessionId &&
    (sessionById.has(pendingSessionLaunch.sessionId) ||
      selectedSessionQuery.session?.id === pendingSessionLaunch.sessionId)
  )
  useEffect(() => {
    if (!pendingSessionLaunch?.sessionId) return
    if (selectedIdRef.current === pendingSessionLaunch.placeholderId) {
      setMobileOverviewSelectedSessionId(pendingSessionLaunch.sessionId)
    }
    void pullHttpPullTransports()
  }, [pendingSessionLaunch?.sessionId, pendingSessionLaunch?.placeholderId, selectedIdRef])
  const pendingSessionSelected = !!(
    pendingSessionLaunch &&
    !pendingSessionResolved &&
    (selectedId === pendingSessionLaunch.placeholderId || selectedId === pendingSessionLaunch.sessionId)
  )
  const pendingPlaceholderSelected = !!(
    pendingSessionLaunch &&
    !pendingSessionLaunch.sessionId &&
    selectedId === pendingSessionLaunch.placeholderId
  )
  const pendingSessionPlaceholder = useMemo(
    () =>
      (pendingSessionSelected || selectedId === pendingSessionLaunch?.placeholderId) && selectedId
        ? pendingSessionLaunch?.session
        : undefined,
    [pendingSessionLaunch, pendingSessionSelected, selectedId]
  )
  const selectedSession = selectedId
    ? (selectedSessionQuery.session?.id === selectedId ? selectedSessionQuery.session : undefined) ??
      sessionById.get(selectedId) ??
      pendingSessionPlaceholder
    : undefined
  // a selected-but-missing row holds the selection and blocks the send — it
  // never substitutes the default chat (see resolveOverviewComposerTarget).
  const { targetId: effectiveTargetId } = resolveOverviewComposerTarget({
    selectedId,
    hasSelectedSession: !!selectedSession,
    defaultChatSessionId,
  })
  const effectiveSession =
    effectiveTargetId === selectedId ? selectedSession : effectiveTargetId
      ? (selectedSessionQuery.session?.id === effectiveTargetId ? selectedSessionQuery.session : undefined) ?? sessionById.get(effectiveTargetId)
      : undefined
  const {
    mainSurface,
    showChatSurface,
    toggleMainSurface,
    terminalOnly,
  } = useOverviewTerminalSurface({
    isFocused,
    session: pendingSessionSelected ? undefined : effectiveSession,
    sessionId: pendingSessionSelected ? undefined : effectiveTargetId,
  })

  // Navigation callers queue an intent before selecting the row and returning to
  // this root. Do not reveal the requested chat until it exists in the live
  // projection or the unfiltered by-id read and owns the composer. Otherwise a
  // cold notification can briefly reveal the previous chat while Zero is still
  // delivering the requested row.
  useEffect(() => {
    const request = mobileChatOpenRequest
    if (!isFocused || !request) return
    const requestedSession =
      sessionById.get(request.sessionId) ??
      (selectedSessionQuery.session?.id === request.sessionId
        ? selectedSessionQuery.session
        : undefined)
    const action = mobileChatOpenRequestAction({
      isFocused,
      requestSessionId: request.sessionId,
      requestedSessionExists: !!requestedSession,
      requestedReadComplete: selectedSessionQuery.result?.type === 'complete',
      waitForSession: request.waitForSession,
      selectedSessionId: selectedId,
      effectiveTargetId,
    })
    if (action === 'reject') {
      // Wait through cold hydration and the targeted by-id read. Once that read
      // completes empty, fail the exact token loudly instead of leaving the user
      // at the board with an intent that can never be consumed. A closed session
      // is the common reason a link lands here and its row is deleted outright,
      // so ask the daemon for the archived record's parent and offer it rather
      // than dead-ending a share/inbox tap.
      if (rejectMobileChatOpenRequest(request.token)) {
        void commands.resolveClosedSessionParent(request.sessionId).then((parentSessionId) => {
          // the archived record can name a parent this client has no row for (a
          // machine-swept session is dropped from the projection but kept on
          // disk), and that parent is not openable: openMobileChat reads Zero,
          // finds nothing, and waits forever with no chat and no error. offer
          // the parent only when the client can actually open it.
          if (!parentSessionId || !sessionById.has(parentSessionId)) {
            Alert.alert('Could not open chat', 'This session is no longer available.')
            return
          }
          Alert.alert('Session closed', 'This session has been closed.', [
            {
              text: 'Go to parent session',
              onPress: () => void openMobileChat(parentSessionId),
            },
            { text: 'Cancel', style: 'cancel' },
          ])
        })
      }
      return
    }
    if (action === 'wait') return
    if (action === 'select') {
      setMobileOverviewSelectedSessionId(request.sessionId)
      showChatSurface()
      return
    }

    appliedMobileChatOpenRequestRef.current = request
    showChatSurface()
    centerSessionInBoard(request.sessionId)
    setPendingMobileChatRevealToken(request.token)
  }, [
    centerSessionInBoard,
    commands,
    effectiveTargetId,
    isFocused,
    mobileChatOpenRequest,
    showChatSurface,
    selectedId,
    selectedSessionQuery.result?.type,
    selectedSessionQuery.session,
    sessionById,
  ])

  const openLaunchSheet = useStableCallback((request: LaunchSheetRequest) => {
    dismissMobileKeyboard()
    launchSheetRef.current?.open(request)
  })
  const openSiblingSheet = useStableCallback((mode: SiblingSheetMode, prompt: string, sourceSessionId?: string, handoffMode?: HandoffMode) => {
    openLaunchSheet({ mode, prompt, sourceSessionId: sourceSessionId ?? effectiveTargetId, handoffMode })
  })

  // a launch the daemon refused returns to the sheet it came from: same choices and text, the reason in a toast
  const launchRetries = useRef(new Map<string, LaunchSheetRequest>())
  const pendingLaunches = usePendingSessionLaunches()
  useEffect(() => {
    for (const launch of pendingLaunches) {
      const retry = launchRetries.current.get(launch.placeholderId)
      if (!launch.error || !retry) continue
      launchRetries.current.delete(launch.placeholderId)
      const text = getComposerDraft(launch.placeholderId).draft
      stashComposerDraft(launch.placeholderId, { draft: '', attachments: [] })
      void closeFailedPendingSessionLaunch(launch.placeholderId)
      showToast(launch.error, { type: 'error', duration: 8000 })
      openLaunchSheet({ ...retry, prompt: text || retry.prompt })
    }
  }, [pendingLaunches, openLaunchSheet])

  const openPendingChat = useStableCallback(async (session: SessionRow, launch: RunPendingLaunch, retry: LaunchSheetRequest, checkout?: PendingCheckout) => {
    const placeholderId = await startPendingSessionLaunch(session, launch, checkout)
    completeOnboarding()
    launchRetries.current.set(placeholderId, retry)
    showChatSurface()
    setMobileOverviewSelectedSessionId(placeholderId)
    selectFocusedChat(placeholderId)
    requestAnimationFrame(() => requestComposerFocus(placeholderId))
  })

  // A selected chat is not required to remain on the live overview board:
  // historical task/inbox/share links deliberately target exited sessions.
  // Only after the unfiltered by-id query proves the row is gone, yield to the
  // previously visited chat — closing the current session goes back, not to
  // the default chat. Only with no earlier visit does the selection clear (and
  // the nothing-selected defaultChat default take over).
  useEffect(() => {
    if (
      isFocused &&
      !mobileChatOpenRequest &&
      selectedSessionLookupId === selectedId &&
      selectedId &&
      !pendingSessionSelected &&
      selectedSessionQuery.result?.type === 'complete'
    ) {
      // startup restoration and ordinary missing-row navigation share one
      // decision, so history cannot override a missing saved chat's defaultChat.
      if (isRestoringMobileOverviewSession(selectedId)) {
        const restored = selectedSessionQuery.session
        setMobileOverviewSelectedSessionId(restored?.id === selectedId && isLive(restored) ? selectedId : undefined)
        return
      }
      if (selectedSession) return
      const previous = chatHistoryBackPast(selectedId)
      setMobileOverviewSelectedSessionId(previous)
      if (previous) centerSessionInBoard(previous)
    }
  }, [
    centerSessionInBoard,
    isFocused,
    mobileChatOpenRequest,
    pendingSessionSelected,
    selectedId,
    selectedSession,
    selectedSessionLookupId,
    selectedSessionQuery.result?.type,
    selectedSessionQuery.session,
  ])

  // open the connect sheet straight into the chosen mode (the native menu rows
  // pick QR vs manual before the sheet appears).
  const openConnect = useCallback((mode: ConnectSheetMode) => {
    void One.Haptics.selection()
    setConnectMode(mode)
    setConnectOpen(true)
  }, [])
  const openSettings = useStableCallback(() => {
    void One.Haptics.selection()
    router.push('/settings')
  })
  const openHelp = useStableCallback(() => {
    void One.Haptics.selection()
    router.push('/help')
  })

  // pull-to-refresh + the connection menu's "Refresh": reload sessions when live,
  // and reconnect (re-establish the daemon + kick Zero) when not. reconnect()
  // resolves when the load it triggers settles, so the spinner tracks real
  // completion; refreshingRef guards against overlapping triggers.
  const [refreshing, setRefreshing] = useState(false)
  const refreshingRef = useRef(false)
  const reconnectTeamMachine = connectionState.reconnect
  const handleRefresh = useCallback(() => {
    if (refreshingRef.current) return
    refreshingRef.current = true
    setRefreshing(true)
    void One.Haptics.impact('soft')

    const completeRefresh = () => {
      refreshingRef.current = false
      setRefreshing(false)
    }
    return Promise.resolve()
      .then(() => reconnectTeamMachine())
      .then(completeRefresh, (err) => {
        completeRefresh()
        throw err
      })
  }, [reconnectTeamMachine])

  // spawn targets — one per project IDENTITY, pointing at its primary tree. the same
  // repo on several machines dedupes to one menu row (self machine's row preferred);
  // the create sheet's machine picker is where the target machine gets chosen.
  const { spawnTargets, newChatMenuItems } = useSpawnMenuItemsForRows(overviewRows)

  // every configured project the create sheet offers, for the board's
  // empty-project headers. the board model drops the ones a session already
  // represents; a machine filter narrows to that machine's projects.
  const emptyProjects = useStableValue(useMemo(
    () => emptyBoardProjects(spawnTargets.filter((target) => selectedMachineIds.length === 0
      || projectRows.some((project) => project.project_id === target.projectId && selectedMachineIds.includes(project.machine_id ?? '')))),
    [projectRows, selectedMachineIds, spawnTargets]
  ))
  const { launchableKeySet, launchableKeySignature } = useMemo(() => {
    const keys: string[] = []
    for (const t of spawnTargets) {
      if (t.treeId) keys.push(t.groupKey)
    }
    return {
      launchableKeySet: new Set(keys),
      launchableKeySignature: keys.slice().sort().join('\n'),
    }
  }, [spawnTargets])
  // held by content: spawnTargets rebuilds on every sessions tick, and a new Set
  // here re-renders every board row through the row comparator.
  const launchableWorkspaceKeys = useStableBySignature(
    launchableKeySet,
    launchableKeySignature,
  )

  // the spawn handlers are stable: they read the spawn form and targets, which
  // change on every sessions tick, and they reach the composer and the board.
  const openSpawnTarget = useStableCallback(
    (target: SpawnTarget, options?: Pick<MobileNewChatRequest, 'prompt' | 'title'>) => {
      if (status !== 'live') {
        // before: jumped to /settings with no explanation — user tapped New Chat
        // and got teleported, no idea why. show the reason first so the redirect
        // reads as "go fix it" instead of "what happened?".
        void One.Haptics.impact('soft')
        Alert.alert(
          'Connect to a daemon first',
          status === 'connecting'
            ? 'Still connecting — try again in a moment.'
            : status === 'error'
              ? 'The current connection has an error. Re-pair or fix the URL in Settings.'
              : 'No daemon connection. Pair one in Settings to start a new chat.',
          [
            { text: 'Open Settings', onPress: () => router.push('/settings') },
            { text: 'Cancel', style: 'cancel' },
          ]
        )
        return
      }
      void One.Haptics.selection()
      openLaunchSheet({ mode: 'new', target, checkout: true, ...options })
    }
  )

  const handleNewChatSelect = useStableCallback(
    (id: string) => {
      const target = spawnTargets.find((t) => t.groupKey === id)
      if (target?.treeId) openSpawnTarget(target)
    }
  )
  const handleCreateSessionShortcut = useStableCallback(() => {
    const targets = spawnTargetsForRows(readBoardRows())
    const currentProjectId = effectiveSession?.project_id
    const target =
      (currentProjectId ? targets.find((t) => t.projectId === currentProjectId) : undefined)
      ?? targets[0]
    if (target) {
      openSpawnTarget(target)
    } else {
      openLaunchSheet({ mode: 'new', sourceSessionId: selectedSession?.id })
    }
  })
  useImperativeHandle(newChatAction, () => handleCreateSessionShortcut, [handleCreateSessionShortcut])

  const selectedProjectId = effectiveSession?.project_id
  const shortcutTarget = (selectedProjectId
    ? spawnTargets.find((target) => target.projectId === selectedProjectId)
    : undefined) ?? spawnTargets[0]
  const shortcutProjectId = shortcutTarget?.projectId
  const shortcutMachineId = shortcutTarget?.treeId
    ? worktreeRows.find((row) => row.worktree_id === shortcutTarget.treeId)?.machine_id
      ?? projectRows.find((row) => row.project_id === shortcutProjectId)?.machine_id
    : undefined
  // the shortcut opens one workspace; the sheet reads other catalogs when selected.
  useEffect(() => {
    if (isFocused && shortcutMachineId && shortcutProjectId) {
      return preloadMachineConfigCatalogRow(shortcutMachineId, shortcutProjectId)
    }
  }, [isFocused, shortcutMachineId, shortcutProjectId])

  const newChatRequest = useMobileNewChatRequest()
  useEffect(() => {
    const request = newChatRequest
    if (!isFocused || launchSheetRef.current?.isOpen() || spawnTargets.length === 0 || !request) return
    const targets = spawnTargetsForRows(readBoardRows())
    const currentProjectId = request.projectId ?? effectiveSession?.project_id
    const target =
      targets.find((candidate) => candidate.projectId === currentProjectId && candidate.treeId) ??
      (request.projectId ? undefined : targets.find((candidate) => candidate.treeId))
    if (!target?.treeId) {
      clearMobileNewChatRequest()
      Alert.alert('Could not open new chat', 'The selected project has no launchable checkout.')
      return
    }
    clearMobileNewChatRequest()
    openSpawnTarget(target, { prompt: request.prompt, title: request.title })
  }, [effectiveSession?.project_id, isFocused, newChatRequest, openSpawnTarget, readBoardRows, spawnTargets, status])

  // the + on each workspace header uses the same machine-independent group key
  // as the board. a peer session can lead the group without breaking the join
  // to the canonical checkout selected above.
  const handleNewChatInWorkspace = handleNewChatSelect

  // Right-swipe and the row menu's New Child Session open the normal
  // launch sheet with the parent's machine and workspace selected and the
  // parent's agent, model, effort and account as editable defaults. launching
  // from the sheet attaches the child under the parent with the parent slug
  // plus the next free number, exactly like the old immediate clone did.
  const onAddSession = useStableCallback((id: string) => {
    openSiblingSheet('child', '', id)
  })

  const { tasks: slotTasks, lanes: slotLanes } = useStaffedLanes(sessionRows, boardActive)
  const [fleetPanel, setFleetPanel] = useState<FleetPanel>()
  const closeFleetPanel = useCallback(() => setFleetPanel(undefined), [])
  const [slotsEditor, setSlotsEditor] = useState<{ laneId: string; seatNumber?: number; open: boolean; visit: number }>()
  const slotLane = slotsEditor && slotTasks.find((task) => task.id === slotsEditor.laneId)
  const openSlotsEditor = useCallback((laneId: string, seatNumber?: number) => {
    setSlotsEditor((previous) => ({ laneId, seatNumber, open: true, visit: (previous?.visit ?? 0) + 1 }))
  }, [])
  const closeSlotsEditor = useCallback(() => {
    setSlotsEditor((current) => current && { ...current, open: false })
  }, [])

  // The one boundary that reveals a chat from the overview. Every caller routes
  // through the consumed root intent, so opening a chat never adds a stack card
  // or raises the keyboard. Kept stable across sessionRows ticks so row
  // memoization never invalidates the whole Chats list on a single row update.
  const openSessionRoute = useStableCallback((id: string) => {
    void openMobileChat(id)
  })

  // Open selected chat from row tap.
  const onOpenSession = useCallback(
    (id: string) => {
      void One.Haptics.selection()
      openSessionRoute(id)
    },
    [openSessionRoute]
  )
  // rows read current reparent targets when their menu opens.
  const readMenuSessionRows = useStableCallback(() => readBoardRows().sessionRows)
  const readMenuMachines = useStableCallback(() => machineRows)
  // a swipe-close hides the row at once and stops the session after a short
  // grace period matching the toast's 2.5s auto-dismiss window.
  const closeSelectedSessions = useStableCallback(async (ids: readonly string[]) => {
    const sessionRows = readMenuSessionRows()
    const selectedRows = sessionRows.filter((row) => ids.includes(row.id))
    const closeRows = selectedRows.filter((row) =>
      !selectedRows.some((parent) => parent.id !== row.id && parent.machine_id === row.machine_id && descendantSessionIds(parent.id, sessionRows).has(row.id))
    )
    const decisions = new Map<string, CloseDecision>()
    for (const row of closeRows) {
      const decision = await confirmCloseSession(row.id, sessionRows)
      if (!decision) return false
      decisions.set(row.id, decision)
    }
    const freshRows = closeRows.filter((row) => !cancelClose.current.has(row.id))
    if (!freshRows.length) return false
    const closeIds = freshRows.map((row) => row.id)
    void One.Haptics.impact('soft')
    const closes = freshRows.map((row) => ({ row, closed: new Promise<boolean>((resolve) => {
      const { id } = row
      const timer = setTimeout(async () => {
        cancelClose.current.set(id, () => false)
        try {
          decisions.get(id)?.settleTasks()
          await commands.stopSession(id)
          resolve(true)
        } catch (error) {
          resolve(false)
          Alert.alert('Could not close session', error instanceof Error ? error.message : String(error))
        }
        cancelClose.current.delete(id)
        setPendingCloseIds((current) => withoutId(current, id))
      }, CLOSE_GRACE_MS)
      cancelClose.current.set(id, () => {
        clearTimeout(timer)
        resolve(false)
        return true
      })
    }) }))
    setPendingCloseIds((current) => new Set([...current, ...closeIds]))
    showMiniToast(closeIds.length === 1 ? 'Ended session' : 'Ended sessions', {
      durationMs: CLOSE_GRACE_MS,
      action: {
        label: 'Undo',
        onPress: () => {
          void One.Haptics.impact('soft')
          const undone = closeIds.filter((id) => cancelClose.current.get(id)?.())
          for (const id of undone) cancelClose.current.delete(id)
          setPendingCloseIds((current) => new Set([...current].filter((id) => !undone.includes(id))))
        },
      },
      secondaryAction: sessionCloseReasonAction(closes, sessionRows, openCloseReason, commands.sendMessageToSession, true),
    })
    return true
  })
  const onCloseSession = useStableCallback(async (id: string) => {
    await closeSelectedSessions([id])
  })
  // the chat target arrives from the row so the getter does not change on every
  // chat switch: that re-rendered every board row. close reads the target when
  // pressed.
  const effectiveTargetIdRef = useLatestRef(effectiveTargetId)
  const toggleMainSurfaceFromMenu = useStableCallback(() => toggleMainSurface())
  // dedicated single-session reparenting: tap a parent directly without opening multi-select.
  const startReparentSession = useStableCallback((id: string) => {
    const rows = readMenuSessionRows()
    const source = rows.find((row) => row.id === id)
    const invalidTargets = new Set<string>([id, ...descendantSessionIds(id, rows)])
    if (source?.parent_id?.trim()) invalidTargets.add(source.parent_id.trim())
    const cancel = beginReparentSession(id, invalidTargets)
    void One.Haptics.impact('soft')
    showMiniToast('Choose a parent chat', {
      durationMs: 86400000,
      action: { label: 'Cancel', onPress: cancel },
      onDismiss: cancel,
    })
  })
  const buildSessionMenuActions = useCallback(
    (session: SessionRow, chatTarget: boolean, getSessions: () => readonly SessionRow[], getMachines: typeof readMenuMachines) => {
      const id = session.id
      const sessionTerminalAvailable = hasTerminal(session) && isWorker(session)
      const sessionTerminalOnly = sessionTerminalAvailable && isTerminalOnly(session)
      return sessionMenuActions({
        session,
        commands,
        openCloseReason,
        relaunchAvailable: !!spawnIntentForSession(session),
        getSessions,
        getMachines,
        onOrganize: () => startReparentSession(session.id),
        // The selected wide overview chat owns the terminal surface. A shell has
        // no chat to swap to, and regular rows already open on tap.
        topAction:
          chatTarget && sessionTerminalAvailable && !sessionTerminalOnly
            ? {
                id: 'swap-surface',
                title: mainSurface === 'chat' ? 'Show Terminal' : 'Show Chat',
                onSelect: toggleMainSurfaceFromMenu,
              }
            : undefined,
        handoffSheet: {
          onReplacement: () => openSiblingSheet('handoff', '', id, 'replace'),
          onAdditional: () => openSiblingSheet('handoff', '', id, 'additional'),
        },
        addChildAction: {
          id: 'add-child-session',
          title: 'New Child Session',
          onSelect: () => onAddSession(id),
        },
        onAfterRestart: (newSessionId) => {
          void openMobileChat(newSessionId, { waitForSession: true })
        },
        onAfterClose: () => {
          if (id === effectiveTargetIdRef.current) {
            setMobileOverviewSelectedSessionId(undefined)
          }
        },
      })
    },
    [commands, effectiveTargetIdRef, mainSurface, onAddSession, openCloseReason, openSiblingSheet, startReparentSession, toggleMainSurfaceFromMenu]
  )
  const getSessionMenuActions = useCallback(
    (session: SessionRow, chatTarget: boolean) => buildSessionMenuActions(session, chatTarget, readMenuSessionRows, readMenuMachines),
    [buildSessionMenuActions, readMenuMachines, readMenuSessionRows]
  )

  // wait for the requested session and surface to commit before opening it.
  useEffect(() => {
    const request = appliedMobileChatOpenRequestRef.current
    if (
      !request ||
      pendingMobileChatRevealToken !== request.token ||
      mobileChatOpenRequest?.token !== request.token ||
      !isFocused ||
      effectiveTargetId !== request.sessionId ||
      // a shell opens straight into its terminal, which reveals the same way.
      (mainSurface !== 'chat' && !terminalOnly)
    ) {
      return
    }
    openFocusedChat(request.sessionId)
    if (request.focusComposer) requestComposerFocus(request.sessionId)
    if (consumeMobileChatOpenRequest(request.token)) {
      appliedMobileChatOpenRequestRef.current = undefined
      setPendingMobileChatRevealToken(undefined)
    }
  }, [
    effectiveTargetId,
    isFocused,
    mainSurface,
    mobileChatOpenRequest,
    pendingMobileChatRevealToken,
    terminalOnly,
  ])

  const openSelectedChat = useStableCallback((id: string) => {
    if (One.platform === 'ios') void One.Haptics.selection()
    if (isFocusedShellWide()) commands.setSelectedSessionId(id)
    selectFocusedChat(id)
  })
  const organizeSelectedSessions = useStableCallback(async (ids: readonly string[], target: string) => {
    const results = await Promise.allSettled(ids.map((id) => commands.organizeSession(id, target)))
    for (let index = 0; index < results.length; index += 1) {
      if (results[index]?.status === 'fulfilled') removeMultipleSession(ids[index]!)
    }
    const failure = results.find((result) => result.status === 'rejected')
    if (failure?.status === 'rejected') {
      Alert.alert('Could not reparent sessions', failure.reason instanceof Error ? failure.reason.message : String(failure.reason))
      return false
    }
    return true
  })
  const selectionParentTargets = useStableCallback((ids: readonly string[]) => {
    const rows = readMenuSessionRows()
    const chosen = ids.map((id) => rows.find((row) => row.id === id))
    if (chosen.some((session) => !session)) return []
    const lists = chosen.map((session) => organizeCandidateTargets(session!, rows))
    return (lists[0] ?? []).filter((target) => lists.every((list) => list.some((item) => item.id === target.id)))
  })
  // in select mode a row's tap files every selected chat under it.
  const reparentSelection = useStableCallback((ids: readonly string[], target: string) => {
    if (!selectionParentTargets(ids).some((item) => item.id === target)) {
      void One.Haptics.notification('error')
      showMiniToast("Can't move under this chat")
      return
    }
    void One.Haptics.impact('soft')
    void organizeSelectedSessions(ids, target).then((done) => {
      if (done) showMiniToast(ids.length === 1 ? 'Chat moved' : 'Chats moved')
    })
  })
  const onSelectSession = useCallback((id: string) => {
    const reparent = getPendingReparent()
    if (reparent) {
      if (id === reparent.sourceId) {
        cancelReparentSession()
        hideMiniToast()
        return
      }
      if (reparent.invalidTargetIds.has(id)) {
        void One.Haptics.notification('error')
        return
      }
      cancelReparentSession()
      hideMiniToast()
      reparentSelection([reparent.sourceId], id)
      return
    }
    const mention = takeMultipleMention()
    if (mention.length) {
      hideMiniToast()
      const current = getComposerDraft(id)
      stashComposerDraft(id, { ...current, draft: [current.draft, ...mention].filter(Boolean).join(' ') })
      openSelectedChat(id)
      return
    }
    const selected = getMultipleSessions()
    if (selected.length) {
      if (selected.includes(id)) removeMultipleSession(id)
      else reparentSelection(selected, id)
      return
    }
    if (handleMobileVoiceAgentTap(id)) return
    openSelectedChat(id)
  }, [reparentSelection, openSelectedChat])
  const onDoubleTapSession = useCallback((id: string) => {
    if (getPendingReparent() || getMultipleSessions().length) {
      onSelectSession(id)
      return
    }
    revertMobileVoiceAgentDoubleTap()
    openSelectedChat(id)
  }, [onSelectSession, openSelectedChat])
  const selectedSessionMenuActions = useStableMenuActions(
    useMemo(
      () => {
        const session = !pendingSessionSelected && effectiveTargetId ? effectiveSession : undefined
        return session ? buildSessionMenuActions(session, true, readMenuSessionRows, () => machineRows) : []
      },
      [buildSessionMenuActions, effectiveTargetId, machineRows, effectiveSession, pendingSessionSelected, readMenuSessionRows]
    ),
    true
  )
  const toggleActiveOnly = useCallback(() => startTransition(() => setActiveOnly((value) => !value)), [setActiveOnly])
  const clearMachineFilter = useCallback(() => startTransition(() => setSelectedMachineIds([])), [setSelectedMachineIds])
  const selectWorkspaceFilter = useCallback((next: string) => startTransition(() => setFilter(next)), [])
  const selectCompanyFilter = useCallback((next: string) => startTransition(() => setSelectedCompany(next)), [setSelectedCompany])
  const selectModelFilter = useCallback((next: string) => startTransition(() => setSelectedModel(next)), [setSelectedModel])
  const selectAccountFilter = useCallback((next: string) => startTransition(() => setSelectedAccount(next)), [setSelectedAccount])
  const clearAllFilters = useCallback(() => {
    startTransition(() => {
      setFilter(OVERVIEW_ALL_ID)
      setSelectedMachineIds([])
      setSelectedCompany('all')
      setSelectedModel('all')
      setSelectedAccount('all')
      setActiveOnly(false)
    })
  }, [setActiveOnly, setSelectedAccount, setSelectedCompany, setSelectedMachineIds, setSelectedModel])
  useEffect(() => registerMachineChatFilter((machineId) => {
    clearAllFilters()
    setSearchText('')
    headerSearch.current?.clearText()
    setSelectedMachineIds([machineId])
  }), [clearAllFilters])

  // both panes paint the same ground; see OVERVIEW_PANE_GROUND.
  const dark = useSystemScheme() === 'dark'
  const skinId = useAppSkinId()
  const hardwareSkin = skinId === 'hardware' || skinId === 'chrome'
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  const skinGround = useAppSkinGround(dark ? 'dark' : 'light')
  const paneBg = skinGround ?? OVERVIEW_PANE_GROUND[dark ? 'dark' : 'light']
  // swipe-to-mic opens the floating bar for that session WITHOUT selecting
  // it: the whole point is firing instructions at other agents without
  // leaving the current chat, and selecting would yank the board, composer
  // and chat over to that session.
  const onStartVoice = useStableCallback((id: string) => {
    const session = readMenuSessionRows().find((row) => row.id === id)
    openQuickDictation(id, session ? sessionDisplaySlug(session) : undefined)
  })
  const voiceSelectedSessions = useStableCallback((ids: readonly string[]) => {
    openMultipleQuickDictation(ids, ids.length === 1 ? '1 session' : `${ids.length} sessions`)
  })
  const selectionMachineTargets = useStableCallback((ids: readonly string[]) => {
    const chosen = ids.flatMap((id) => {
      const session = sessionById.get(id)
      return session ? [session] : []
    })
    return machineMoveTargets(machineRows, chosen)
  })
  const moveSelectedSessionsToMachine = useStableCallback(async (ids: readonly string[], target: string) => {
    const failures: string[] = []
    for (const id of ids) {
      try {
        if (sessionById.get(id)?.machine_id !== target) {
          await commands.moveSessionToMachine(id, target)
        }
        removeMultipleSession(id)
      } catch (error) {
        failures.push(error instanceof Error ? error.message : String(error))
      }
    }
    if (failures.length) Alert.alert('Could not move all sessions to machine', failures.join('\n\n'))
    return failures.length === 0
  })
  useEffect(() => {
    onSelectionActions({
      close: closeSelectedSessions,
      organize: organizeSelectedSessions,
      moveToMachine: moveSelectedSessionsToMachine,
      voice: voiceSelectedSessions,
      parentTargets: selectionParentTargets,
      machineTargets: selectionMachineTargets,
    })
  }, [closeSelectedSessions, moveSelectedSessionsToMachine, onSelectionActions, organizeSelectedSessions, selectionMachineTargets, selectionParentTargets, voiceSelectedSessions])

  // the board is inset by whatever sits over its edges:
  // the split's header and composer, or the shell's translucent bars.
  // a wide window shows the picked chat beside the list, or unless recovering
  // from a crash the first agent's, as the desktop shell picks one.
  const skipWideAutoSelect = useSkipWideAutoSelect()
  const firstChat = useMemo(
    () => (cards.find((card) => !card.pinned && !isTerminalOnly(card.session)) ?? cards[0])?.sessionId,
    [cards],
  )
  // the first chat stays put as others move ahead of it, until it leaves the list.
  const [unpickedChat, setUnpickedChat] = useState(firstChat)
  if (unpickedChat !== firstChat && !cards.some((card) => card.sessionId === unpickedChat)) setUnpickedChat(firstChat)
  const wideChatController = useFocusedChatController(
    detailShown ? (wideChat.sessionId ?? (skipWideAutoSelect ? undefined : unpickedChat)) : undefined,
    wideChat.history.length > 0,
    cards,
    selectedSession,
  )
  // the board, the list's menu and the list's bar read only parts of the
  // controller, which moves on every tick of the focused chat's own session
  const wideChatSessionId = wideChatController?.session.id
  // a wide window tiles both columns until the sidebar toggle hides the list.
  // upright, automatic shows the chat with the list behind the toggle; a pick
  // closes the list over the chat, and the overlay closing returns to automatic.
  const restingVisibility: SplitVisibility = wide ? 'all' : 'automatic'
  const [columnVisibility, setColumnVisibility] = useState<SplitVisibility>(restingVisibility)
  const handleColumnVisibility = useStableCallback((next: SplitVisibility) => {
    // folded, the split shows one column and reports the other as hidden
    if (!detailShown) return
    if (next === 'detailOnly') listHiddenAt.current = Date.now()
    setColumnVisibility(next === 'detailOnly' && !wide ? 'automatic' : next)
  })
  // folding the Duo hides the list too. with the app away, or leaving as the
  // Duo closes, that report reads as a tap on the toggle, so coming back undoes it.
  const listHiddenAt = useRef(0)
  const showList = useStableCallback(() => setColumnVisibility('all'))
  const restoreList = useStableCallback(() => setColumnVisibility(restingVisibility))
  useEffect(() => {
    let leftAt = Infinity
    return One.AppState.subscribe((state) => {
      if (state !== 'active') leftAt = Math.min(leftAt, Date.now())
      else {
        if (listHiddenAt.current > leftAt - FOLD_LEAVE_MS) restoreList()
        leftAt = Infinity
      }
    })
  }, [restoreList])
  useLayoutEffect(() => setColumnVisibility(restingVisibility), [detailShown, restingVisibility, wideChatSessionId])
  // upright, anything but automatic is the list open over the chat.
  const listOverChat = !wide && detailShown && columnVisibility !== 'automatic'
  useLayoutEffect(() => {
    setListOverChat(listOverChat)
    return () => setListOverChat(false)
  }, [listOverChat])
  const besideChat = !!wideChatController
  const boardSelectedId = detailShown ? (wideChatSessionId ?? selectedId) : undefined
  const attention = useNeedsAttention(boardCards, boardSelectedId, false)
  const attentionMenuActions = attention.getMenuActions
  // a row that needs the person leads its menu with Done and Snooze
  const getBoardMenuActions = useCallback((session: SessionRow, chatTarget: boolean) => {
    const actions = getSessionMenuActions(session, chatTarget)
    const triage = attentionMenuActions(session)
    return triage ? [{ kind: 'section' as const, id: 'attention', items: triage }, ...(actions ?? [])] : actions
  }, [attentionMenuActions, getSessionMenuActions])
  // held on the board's real inputs: the screen rebuilds every tick, but the
  // board element only rebuilds when its own props move.
  const renderBoard = useCallback((
    topInset: number,
    bottomInset: number,
    ground: string = paneBg,
    header?: ReactNode,
    headerHeight: number = 0,
  ) => (
      <OverviewGrid
        // match the chat ground while the board covers the stage.
        groundColor={ground}
        onContentLayout={onBoardContentLayout}
        cards={boardCards}
        liveSessions={boardActive && !demoMode}
        recentlyClosedCards={activeOnly ? NO_CARDS : recentlyClosedCards}
        stuckCards={activeOnly ? NO_CARDS : stuckCards}
        // the wide shell marks the chat its detail column shows and the split
        // layout the chat under the list. a phone list pushes each chat, so it
        // marks none, as a navigation list does; a mark there stuck on whichever
        // chat the overview last selected.
        selectedSessionId={boardSelectedId}
        attention={attention.entries}
        chatTargetSessionId={detailShown ? effectiveTargetId : undefined}
        centerSessionRequest={centerSessionRequest}
        onSelectSession={onSelectSession}
        onDoubleTapSession={onDoubleTapSession}
        onCloseSession={onCloseSession}
        onStartVoice={onStartVoice}
        onAddSession={onAddSession}
        getSessionMenuActions={getBoardMenuActions}
        onOpenSession={onOpenSession}
        onNewChatInWorkspace={handleNewChatInWorkspace}
        launchableWorkspaceKeys={launchableWorkspaceKeys}
        topInset={topInset}
        header={header}
        headerHeight={headerHeight}
        headerActive={!!header && headerHeight > 0}
        bottomInset={bottomInset}
        edgeEffects={CHATS_LIST_EDGES}
        filter={filter}
        searchQuery={deferredSearchText}
        hideFilterRow
        // seed the list while covered, then defer focus return so a rapid
        // back-and-tap stays interruptible on phones.
        active={boardActive}
        orderResetKey={sortMode}
        onRefresh={handleRefresh}
        refreshing={refreshing}
        selectedMachineIds={selectedMachineIds}
        emptyProjects={emptyProjects}
        slotLanes={slotLanes}
        onConfigureSlots={openSlotsEditor}
        publishMainOrder
      />
    ),
    [activeOnly, attention.entries, boardActive, boardCards, boardSelectedId, centerSessionRequest, detailShown, effectiveTargetId, emptyProjects, filter, getBoardMenuActions, handleNewChatInWorkspace, handleRefresh, launchableWorkspaceKeys, onAddSession, onBoardContentLayout, onCloseSession, onDoubleTapSession, onOpenSession, onSelectSession, onStartVoice, openSlotsEditor, paneBg, recentlyClosedCards, deferredSearchText, refreshing, selectedId, selectedMachineIds, slotLanes, sortMode, stuckCards, wideChatSessionId]
  )

  // the non-daemon transport's status, over the board's top trailing corner.
  // held: the pill only moves with the transport, not with session ticks.
  const cloudPill = useCallback((top: number) =>
    cloudTransport.mode !== 'daemon' ? (
      <div
        {...cloudStatusPill}
        data-testid="mobile-overview-cloud-status"
        aria-label={`Cloud ${cloudPresentation.label}`}
        style={{ top }}
      >
        <div {...cloudDot} style={{ backgroundColor: `var(--${cloudPresentation.color})` }} />
        <span {...cloudPillText}>
          Cloud
        </span>
      </div>
    ) : null,
    [cloudPresentation.color, cloudPresentation.label, cloudTransport.mode]
  )

  // the app's quick menu behind the logo at the top left: settings and the
  // reset shortcuts from its reset section, one tap from the list.
  const confirmClearRestart = useCallback(() => {
    Alert.alert('Clear local data and restart?', 'The sync cache, session snapshot and message drafts are cleared. Everything re-syncs from the daemon.', [
      { text: 'Cancel', style: 'cancel' },
      { text: 'Clear and Restart', style: 'destructive', onPress: () => void resetLocalState() },
    ])
  }, [])
  const otaUpdate = useOtaUpdateState()
  const updateAndReload = useCallback(async () => {
    const outcome = await triggerOtaCheck({ manual: true })
    if (outcome === 'error') {
      Alert.alert('Couldn’t update', 'Check your connection and try again.')
    } else if (outcome === 'staged') {
      showMiniToast(otaOutcomeMessage(outcome))
    }
  }, [])
  // the one place the app says it is offline: everything else keeps reading the saved data.
  const offline = !connected && !demoMode
  const reportIssue = useStableCallback(() =>
    openMobileIssueReporter({ sessionById, defaultChat, sessionsRead }, connectionState.readDiagnostics(), undefined),
  )
  // the logo menu: on iPhone it sits inline at the top-left of the list on the
  // surface (no floating glass) and scrolls with content; on split layouts the
  // toolbar owns the glass slot.
  const buildLogoMenu = useCallback(
    (inline: boolean, retro = false) => (
      <UI.Menu.Root>
        <UI.Menu.Trigger aria-label="Team Machine">
          <div data-testid="shell-logo-menu" {...(retro ? retroLogoSlot : inline ? inlineLogoSlot : logoSlot)}>
            <img
              {...(inline && !retro
                ? (otaUpdate === 'updating' ? inlineLogoUpdating : inlineLogoImage)
                : (otaUpdate === 'updating' ? logoUpdating : logoImage))}
              src={logo}
              alt=""
            />
            {offline ? (
              <div {...(inline ? inlineLogoOfflineDot : logoOfflineDot)} data-testid="shell-logo-offline-dot" />
            ) : otaUpdate === 'none' ? null : (
              <div {...(inline ? inlineLogoUpdateDot : logoUpdateDot)} data-testid="shell-logo-update-dot" />
            )}
          </div>
        </UI.Menu.Trigger>
        <UI.Menu.Popup data-testid="shell-logo-menu-content">
          {offline ? (
            <UI.Menu.Group>
              <UI.Menu.GroupLabel className="tm-menu-label">Not Connected</UI.Menu.GroupLabel>
              <UI.Menu.Item data-testid="shell-logo-reconnect" onClick={() => void handleRefresh()}>Reconnect</UI.Menu.Item>
              <UI.Menu.Item onClick={() => openConnect('manual')}>Connection…</UI.Menu.Item>
            </UI.Menu.Group>
          ) : null}
          {otaUpdate === 'none' ? null : (
            <UI.Menu.Group>
              <UI.Menu.Item
                data-testid="shell-logo-update"
                disabled={otaUpdate === 'updating'}
                onClick={() => void updateAndReload()}
              >
                {otaUpdate === 'updating' ? 'Updating…' : 'Update and Reload'}
              </UI.Menu.Item>
            </UI.Menu.Group>
          )}
          {demoMode ? (
            <UI.Menu.Group>
              <UI.Menu.Item onClick={() => openConnect('scan')}>Pair Mac</UI.Menu.Item>
              <UI.Menu.Item onClick={exitDemoMode}>Exit Demo</UI.Menu.Item>
            </UI.Menu.Group>
          ) : null}
          <UI.Menu.Group>
            {retro ? <>
              <UI.Menu.Item onClick={openOwnerStatus}>Status Notes</UI.Menu.Item>
              <UI.Menu.Item onClick={openSaved}>Saved</UI.Menu.Item>
              {!offline ? <UI.Menu.Item onClick={() => void handleRefresh()}>Refresh</UI.Menu.Item> : null}
            </> : null}
            {One.platform === 'ios' ? (
              <UI.Menu.Item data-testid="shell-logo-changelog" onClick={() => void presentOtaChangelog()}>
                Changelog
              </UI.Menu.Item>
            ) : null}
            <UI.Menu.Item onClick={() => openSettings()}>Settings</UI.Menu.Item>
            <UI.Menu.Item data-testid="shell-logo-report-issue" onClick={reportIssue}>Report Issue</UI.Menu.Item>
            {typeof (globalThis as { __oneDevMenuOpen?: () => boolean }).__oneDevMenuOpen === 'function' ? (
              <UI.Menu.Item
                onClick={() => (globalThis as { __oneDevMenuOpen?: () => boolean }).__oneDevMenuOpen?.()}
              >
                Developer Menu
              </UI.Menu.Item>
            ) : null}
          </UI.Menu.Group>
          <UI.Menu.Group>
            <UI.Menu.Item onClick={() => void reloadApp()}>Restart</UI.Menu.Item>
            <UI.Menu.Item destructive onClick={() => confirmClearRestart()}>
              Clear Data and Restart
            </UI.Menu.Item>
          </UI.Menu.Group>
        </UI.Menu.Popup>
      </UI.Menu.Root>
    ),
    [confirmClearRestart, exitDemoMode, handleRefresh, offline, openConnect, openOwnerStatus, openSaved, openSettings, otaUpdate, reportIssue, updateAndReload]
  )
  const logoMenu = useMemo(() => buildLogoMenu(false), [buildLogoMenu])
  const inlineLogoHeader = useMemo(
    () => (
      <div
        {...inlineLogoHeaderRow}
        style={headerSearchActive ? { opacity: 0, pointerEvents: 'none' } : undefined}
      >
        {buildLogoMenu(true)}
      </div>
    ),
    [buildLogoMenu, headerSearchActive]
  )
  // the feed folds into Home as a row of cards under the title, and its last
  // card opens the whole feed
  const foldable = useFoldable()
  const feedCards = useMemo(() => <FeedCardRow active={boardActive} onAll={onOpenFeed} />, [boardActive, onOpenFeed])
  const homeHeader = useMemo(
    () => (
      <div style={{ display: 'flex', flexDirection: 'column' }}>
        <div style={{ height: 58, display: 'flex', flexDirection: 'column' }}>{inlineLogoHeader}</div>
        {feedCards}
      </div>
    ),
    [feedCards, inlineLogoHeader]
  )
  // a phone's list hands its more menu to the shell's bar over the tabs; the
  // selected chat's actions stay in that chat's own menu.
  const shellMenu = useMemo<ShellMenu>(
    () => ({
      items: [
        {
          type: 'section',
          id: 'app-section',
          title: '',
          children: [
            ...(otaUpdate !== 'none'
              ? [{
                  type: 'action' as const,
                  id: 'ota-update',
                  title: otaUpdate === 'updating' ? 'Updating…' : 'Update and Reload',
                  systemImage: 'arrow.down.circle' as const,
                  disabled: otaUpdate === 'updating',
                }]
              : []),
            { type: 'action', id: 'settings', title: 'Settings', systemImage: 'gearshape' },
            ...(One.platform === 'ios'
              ? [{ type: 'action' as const, id: 'changelog', title: 'Changelog', systemImage: 'doc.text' as const }]
              : []),
            ...(One.platform === 'ios'
              ? [{ type: 'action' as const, id: 'people', title: 'People', systemImage: 'person.2' as const }]
              : []),
            { type: 'action', id: 'help', title: 'Help', systemImage: 'questionmark.circle' },
            {
              type: 'submenu',
              id: 'fleet',
              title: 'Fleet',
              systemImage: 'square.stack.3d.up',
              children: FLEET_PANELS.map((item) => ({ type: 'action' as const, ...item })),
            },
            {
              type: 'submenu',
              id: 'connection',
              title: 'Connection',
              systemImage: 'antenna.radiowaves.left.and.right',
              children: [
                ...CONNECT_MODES.map((item) => ({ type: 'action' as const, id: `connect-${item.mode}`, title: item.title, help: item.subtitle })),
                ...(demoMode ? [{ type: 'action' as const, id: 'exit-demo', title: 'Exit Demo', help: 'Return to setup and pairing' }] : []),
                { type: 'action', id: 'refresh', title: reconnectMenuTitle, help: reconnectMenuSubtitle },
              ],
            },
          ],
        },
        {
          // bottom-bar SwiftUI menu opens upward, rendering the last section at the top.
          type: 'section',
          id: 'display-section',
          title: 'Team Machine',
          children: [
            { type: 'action', id: 'row-title', title: overviewRowTitleToggleLabel(rowTitle), systemImage: 'number' },
          ],
        },
      ],
      onAction: (id) => {
        if (id === 'row-title') toggleOverviewRowTitle()
        else if (id === 'ota-update') void updateAndReload()
        else if (id === 'changelog') void presentOtaChangelog()
        else if (id === 'settings') openSettings()
        else if (id === 'people') openPeopleSheet(EVERYONE)
        else if (id === 'help') openHelp()
        else if (id === 'exit-demo') exitDemoMode()
        else if (id === 'refresh') void handleRefresh()
        else {
          const fleet = FLEET_PANELS.find((item) => item.id === id)
          if (fleet) {
            setFleetPanel(fleet.id)
            return
          }
          const mode = CONNECT_MODES.find((item) => `connect-${item.mode}` === id)?.mode
          if (mode) openConnect(mode)
        }
      },
    }),
    [exitDemoMode, handleRefresh, openConnect, openHelp, openSettings, otaUpdate, reconnectMenuSubtitle, reconnectMenuTitle, rowTitle, updateAndReload],
  )
  useEffect(() => onShellMenu(shellMenu), [onShellMenu, shellMenu])
  // held so a tick that changes no menu input does not rebuild the toolbar's
  // more-menu node and re-walk its native menu.
  const listMoreMenu = useMemo(
    () => (
      <Swift.Slot width={42} height={30}>
        <OverviewMoreMenu
          // a chat beside the list has its own menu in its composer.
          sessionActions={besideChat ? NO_MENU_ACTIONS : selectedSessionMenuActions}
          onOpenConnect={openConnect}
          onOpenSettings={openSettings}
          onOpenHelp={openHelp}
          onOpenFleet={setFleetPanel}
          onRefresh={handleRefresh}
          reconnectMenuSubtitle={reconnectMenuSubtitle}
          reconnectMenuTitle={reconnectMenuTitle}
        />
      </Swift.Slot>
    ),
    [handleRefresh, openConnect, openHelp, openSettings, reconnectMenuSubtitle, reconnectMenuTitle, besideChat, selectedSessionMenuActions]
  )
  const compactHeader = !detailShown && !showOnboarding
  const retroHeader = isRetro && compactHeader
  // the hardware console's header buttons are its keycaps rather than glass
  const keyedHeader = retroHeader || (skinId === 'hardware' && compactHeader)
  const retroLogoMenu = useMemo(() => retroHeader ? buildLogoMenu(true, true) : undefined, [buildLogoMenu, retroHeader])
  const workspaceFilter = useMemo(
    () => (
      <OverviewWorkspaceFilterButton
        bare
        size={TOOLBAR_SLOT_SIZE}
        trigger={retroHeader ? <RetroBarTitle disclosure>Timeline</RetroBarTitle> : undefined}
        workspaces={workspaces}
        workspaceActive={filter}
        onWorkspaceSelect={selectWorkspaceFilter}
        workspaceTotal={displayCards.length}
        machines={machineList}
        selectedMachineIds={selectedMachineIds}
        onMachineSelect={toggleMachine}
        onClearMachines={clearMachineFilter}
        companies={modelCompanies}
        selectedCompany={selectedCompany}
        onCompanySelect={selectCompanyFilter}
        models={sessionModels}
        selectedModel={selectedModel}
        onModelSelect={selectModelFilter}
        accounts={sessionAccounts}
        selectedAccount={selectedAccount}
        onAccountSelect={selectAccountFilter}
        sortMode={sortMode}
        onSortChange={setOverviewSort}
        activeOnly={activeOnly}
        onToggleActiveOnly={toggleActiveOnly}
        onClearAll={clearAllFilters}
        following={following}
        onToggleFollow={toggleFollow}
      />
    ),
    [activeOnly, clearAllFilters, clearMachineFilter, displayCards.length, filter, following, machineList, modelCompanies, retroHeader, selectedAccount, selectedCompany, selectedMachineIds, selectedModel, selectAccountFilter, selectCompanyFilter, selectModelFilter, selectWorkspaceFilter, sessionAccounts, sessionModels, sortMode, toggleActiveOnly, toggleFollow, toggleMachine, workspaces],
  )
  const statusLabel = standingStatusCount > 0 ? `Status notes, ${standingStatusCount}` : 'Status notes'
  const statusSymbol = standingStatusCount > 0 ? 'megaphone.fill' : 'megaphone'
  const showNativeHeader = compactHeader && !isChrome
  // the cover display's side rail holds the native header items, so new chat and more
  // stand there and leave the bottom bar to the recent chats
  const coverRail = useCoverDisplay()
  const headerOptions = useMemo<StackScreenOptions>(() => ({
    ...OVERVIEW_HEADER_OPTIONS,
    headerShown: showNativeHeader,
    ...(retroHeader && {
      ...RETRO_HEADER_OPTIONS,
      headerTitle: () => workspaceFilter,
      unstable_headerLeftItems: () => [headerKeyItem(retroLogoMenu)],
    }),
    unstable_headerRightItems: retroHeader ? () => [
      headerKeyItem(<HeaderKey skin="retro" symbol="magnifyingglass" label="Search" onPress={() => setKeyedSearchOpen(true)} />),
      headerKeyItem(<HeaderKey skin="retro" symbol="square.and.pencil" label="New chat" prominent onPress={handleCreateSessionShortcut} />),
    ] : showNativeHeader ? () => [
      ...(coverRail ? [
        {
          type: 'button' as const,
          identifier: 'shell-new-chat',
          label: 'New Chat',
          icon: { type: 'sfSymbol' as const, name: 'plus' as const },
          tintColor: systemColor.systemBlue,
          onClick: handleCreateSessionShortcut,
        },
        {
          type: 'menu' as const,
          identifier: 'shell-more',
          label: 'More',
          icon: { type: 'sfSymbol' as const, name: 'ellipsis' as const },
          menu: shellHeaderMenu(shellMenu),
        },
      ] : []),
      {
        type: 'button',
        identifier: 'overview-owner-status-button',
        label: statusLabel,
        icon: { type: 'sfSymbol', name: statusSymbol },
        onClick: openOwnerStatus,
      },
      {
        type: 'button',
        label: 'Saved',
        icon: { type: 'sfSymbol', name: 'bookmark' },
        onClick: openSaved,
      },
      { type: 'custom', element: workspaceFilter },
    ] : undefined,
    ...(keyedHeader && !retroHeader && showNativeHeader && {
      unstable_headerRightItems: headerKeyItems('hardware', () => [
        { type: 'button', identifier: 'overview-owner-status-button', label: statusLabel, icon: { type: 'sfSymbol', name: statusSymbol }, onClick: openOwnerStatus },
        { type: 'button', label: 'Saved', icon: { type: 'sfSymbol', name: 'bookmark' }, onClick: openSaved },
        { type: 'custom', element: <HardwareKeycap as="div">{workspaceFilter}</HardwareKeycap> },
        { type: 'button', label: 'Search', icon: { type: 'sfSymbol', name: 'magnifyingglass' }, onClick: () => setKeyedSearchOpen(true) },
      ]),
    }),
    // the system's search button morphs its glass capsule into the field
    headerSearchBarOptions: showNativeHeader && (!keyedHeader || keyedSearchOpen) ? {
      ref: headerSearch,
      placeholder: 'Search',
      placement: keyedHeader ? 'stacked' : 'integratedButton',
      autoFocus: keyedHeader,
      hideWhenScrolling: keyedHeader ? false : undefined,
      onCancelButtonPress: keyedHeader ? closeHeaderSearch : undefined,
      obscureBackground: false,
      hideNavigationBar: false,
      onChange: (event) => setSearchText(event.target.value),
      onFocus: handleHeaderSearchFocus,
      onBlur: handleHeaderSearchEnd,
      onClose: closeHeaderSearch,
    } : undefined,
  }), [closeHeaderSearch, coverRail, handleCreateSessionShortcut, handleHeaderSearchEnd, handleHeaderSearchFocus, keyedHeader, keyedSearchOpen, openOwnerStatus, openSaved, retroHeader, retroLogoMenu, setSearchText, shellMenu, showNativeHeader, statusLabel, statusSymbol, workspaceFilter])

  const listToolbar = useMemo(
    () => detailShown ? (
      <Swift.Toolbar>
        <Swift.Toolbar.Content>
          <Swift.ToolbarItemGroup placement="topBarLeading">
            {wide ? null : <Swift.Slot width={LOGO_SLOT_WIDTH} height={TOOLBAR_SLOT_SIZE}>{logoMenu}</Swift.Slot>}
            <Swift.Button label="New Chat" systemImage="square.and.pencil" onPress={handleCreateSessionShortcut} />
          </Swift.ToolbarItemGroup>
          <Swift.ToolbarItemGroup placement="topBarTrailing">
            <Swift.Button
              testID="overview-owner-status-button"
              label={statusLabel}
              systemImage={statusSymbol}
              onPress={openOwnerStatus}
            />
            <Swift.Button label="Saved" systemImage="bookmark" onPress={openSaved} />
            <Swift.Button testID="overview-settings-button" label="Settings" systemImage="gearshape" onPress={openSettings} />
            <Swift.Slot width={TOOLBAR_SLOT_SIZE} height={TOOLBAR_SLOT_SIZE}>{workspaceFilter}</Swift.Slot>
            {listMoreMenu}
          </Swift.ToolbarItemGroup>
        </Swift.Toolbar.Content>
      </Swift.Toolbar>
    ) : null,
    [detailShown, foldable, handleCreateSessionShortcut, listMoreMenu, logoMenu, openOwnerStatus, openSaved, openSettings, statusLabel, statusSymbol, wide, workspaceFilter],
  )
  // held on the board's inputs: the bars drive the insets, and the board and
  // pill only rebuild when their own props move, not on each tick.
  const demoBanner = useCallback((top: number) =>
    demoMode ? (
      <div {...demoModeBannerWrap} style={{ top }} data-testid="mobile-overview-demo-banner">
        <div {...demoModeBanner}>
          <span {...demoModeLabel}>Demo Workspace</span>
          <Swift.Button
            testID="demo-banner-pair"
            label="Connect"
            swiftStyle={DEMO_PAIR_BUTTON}
            onPress={() => openConnect('scan')}
          />
          <Swift.Button
            testID="demo-banner-exit"
            label="Exit"
            swiftStyle={DEMO_EXIT_BUTTON}
            onPress={exitDemoMode}
          />
        </div>
      </div>
    ) : null,
    [exitDemoMode, openConnect],
  )

  const barFocused = wide && isFocused
  const chromeTopHeader = isChrome && compactHeader
  const boardColumn = useMemo(
    () => (
      <UI.SafeArea.Provider style={overlayAbsoluteFill}>
        <BarInsets focused={barFocused} wide={wide}>
          {(bars, measure) => (
            // the split's sidebar paints the flat system background, black in
            // dark and white in light, like the chat beside it: iOS's own
            // sidebar material is gray in dark, and this uses the flat ground
            // (gui/conformance/duo/README.md). its selected row is marked as a
            // native sidebar marks it.
            <div {...boardBars} ref={measure} style={{ position: 'relative', paddingLeft: bars.left, paddingRight: bars.right }}>
              {hardwareSkin ? <Skinned skin="app.ground" state={{ dark }} style={overlayAbsoluteFill} /> : null}
              {chromeTopHeader ? (
                <div
                  style={{
                    position: 'absolute',
                    top: bars.top + 8,
                    right: 14,
                    zIndex: 6,
                    display: 'flex',
                    flexDirection: 'row',
                    alignItems: 'center',
                  }}
                >
                  <ChromeDockShell
                    testID="chrome-overview-topbar"
                    style={{
                      display: 'flex',
                      flexDirection: 'row',
                      alignItems: 'center',
                      gap: 5,
                      paddingTop: 6,
                      paddingBottom: 6,
                      paddingLeft: 10,
                      paddingRight: 10,
                    }}
                  >
                    <HardwareKeycap
                      type="button"
                      aria-label={statusLabel}
                      onClick={openOwnerStatus}
                      style={{ width: 36, height: 32 }}
                    >
                      <iOS.Image
                        systemName={statusSymbol}
                        swiftStyle={{ font: 'subheadline', foregroundColor: 'primary' }}
                      />
                    </HardwareKeycap>
                    <HardwareKeycap
                      type="button"
                      aria-label="Saved"
                      onClick={openSaved}
                      style={{ width: 36, height: 32 }}
                    >
                      <iOS.Image
                        systemName="bookmark"
                        swiftStyle={{ font: 'subheadline', foregroundColor: 'primary' }}
                      />
                    </HardwareKeycap>
                    <div
                      style={{
                        width: 36,
                        height: 32,
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'center',
                      }}
                    >
                      {workspaceFilter}
                    </div>
                    <HardwareKeycap
                      type="button"
                      aria-label="Settings"
                      onClick={openSettings}
                      style={{ width: 36, height: 32 }}
                    >
                      <iOS.Image
                        systemName="gearshape"
                        swiftStyle={{ font: 'subheadline', foregroundColor: 'primary' }}
                      />
                    </HardwareKeycap>
                  </ChromeDockShell>
                </div>
              ) : null}
              <div style={{ flex: 1, display: 'flex', flexDirection: 'column', position: 'relative', zIndex: 1 }}>
                <OverviewSidebarRowsContext value={wide ? SPLIT_SIDEBAR_ROWS : PHONE_SIDEBAR_ROWS}>
                  {renderBoard(
                    retroHeader
                      ? bars.top + (demoMode ? DEMO_BANNER_INSET : 0)
                      : compactHeader
                      ? (chromeTopHeader
                          ? bars.safeTop + (demoMode ? DEMO_BANNER_INSET : 0)
                          : Math.max(0, bars.top - NAV_BAR_HEIGHT) + (demoMode ? DEMO_BANNER_INSET : 0))
                      : bars.top + (demoMode ? DEMO_BANNER_INSET : 0),
                    bars.bottom + dockInset + (isChrome ? 74 : 0),
                    hardwareSkin ? 'transparent' : (dark ? '#000000' : '#ffffff'),
                    detailShown ? (foldable ? undefined : feedCards) : compactHeader && !retroHeader ? homeHeader : undefined,
                    detailShown ? (foldable ? 0 : FEED_CARD_ROW_HEIGHT) : compactHeader && !retroHeader ? 58 + FEED_CARD_ROW_HEIGHT : 0,
                  )}
                </OverviewSidebarRowsContext>
              </div>
              {demoBanner(bars.top + (chromeTopHeader ? 66 : 6))}
              {cloudPill(bars.top + (chromeTopHeader ? 68 : 8))}
            </div>
          )}
        </BarInsets>
      </UI.SafeArea.Provider>
    ),
    [barFocused, chromeTopHeader, cloudPill, compactHeader, dark, demoBanner, detailShown, feedCards, foldable, hardwareSkin, homeHeader, isChrome, openOwnerStatus, openSaved, openSettings, renderBoard, retroHeader, statusLabel, statusSymbol, wide, dockInset, workspaceFilter]
  )
  const detailActive = isFocused && wideChatController !== undefined
  // held: the split view wrapper re-renders its native view on each new element,
  // so a tick must not hand it one unless its own props moved.
  // the Duo keeps the split while folded, collapsed to its list, so folding and
  // unfolding resize the list instead of rebuilding it.
  const splitHeld = detailShown || foldable
  const shellSplit = useMemo(
    () => splitHeld ? (
      <Swift.NavigationSplitView
        style={SHELL_SPLIT}
        // the system hides the list as it folds; a value that moves on opening brings it back
        columnVisibility={detailShown ? columnVisibility : 'detailOnly'}
        onColumnVisibilityChange={handleColumnVisibility}
        preferredCompactColumn="sidebar"
      >
        <Swift.NavigationSplitView.Sidebar
          swiftStyle={{
            // no title: the tab names the page, and the bar's six controls fill it.
            navigationBarTitleDisplayMode: 'inline',
            // the column hosts the board inside the safe area unless told not to.
            ignoresSafeAreaWithSafeAreaRegions: 'container',
            // the field's focus stays native: echoing it through react raced the
            // system's own focus changes (a menu taking first responder) and
            // opened and closed the field over and over.
            ...(detailShown
              ? { searchable: { value: searchText, onChange: setSearchText } }
              : { toolbarVisibility: { visibility: 'hidden', bars: 'navigationBar' } }),
            // the bar and the search field were two rows. the
            // system's minimized search is one button in the bar that opens the
            // field in place.
            searchToolbarBehavior: 'minimize',
            // the person drags the open Duo's divider, which the system remembers.
            // last, since the modifiers above hide the width from the split view.
            ...(wide && foldable && { navigationSplitViewColumnWidthWithMinAndIdealAndMax: DUO_LIST_WIDTH }),
          }}
        >
          {listToolbar}
          {/* the column runs the board under its translucent bars. its own provider
              reads the bars' insets off the hosting view, so the rows start below
              them and scroll beneath, and stay clear of the Duo's side column.
              it fills the column absolutely: flex 1 under the column's absolute
              slot grew to the content height, leaving the list nothing to scroll. */}
          {boardColumn}
        </Swift.NavigationSplitView.Sidebar>
        <Swift.NavigationSplitView.Detail swiftStyle={focusedChatBarStyle(wideChatController)}>
          {focusedChatToolbar(wideChatController, foldable ? showFeedPanel : undefined)}
          <FocusedChatDetail chat={wideChatController} active={detailActive} onShowList={detailShown && !wide ? showList : undefined} />
        </Swift.NavigationSplitView.Detail>
      </Swift.NavigationSplitView>
    ) : null,
    [boardColumn, columnVisibility, detailActive, detailShown, foldable, handleColumnVisibility, listToolbar, searchText, setSearchText, showList, splitHeld, wide, wideChatController]
  )

  return (
    <AgentPauseProvider cards={cards}>
      <Stack.Screen options={headerOptions} />
      <div {...overviewScreen} data-testid="mobile-overview-screen" style={{ backgroundColor: paneBg }}>
        {nextOnboardingStage ? (
          <OnboardingFlow
            stage={nextOnboardingStage}
            focused={isFocused}
            onScanQr={() => openConnect('scan')}
            onManualConnect={() => openConnect('manual')}
            onExploreDemo={enterDemoMode}
            onStart={({ folder, agent }) => openLaunchSheet({ mode: 'new', checkout: true, folder, agent })}
            onReady={hideOnboardingSplash}
          />
        ) : (
          <>
            {splitHeld ? shellSplit : boardColumn}

            {/* the dictation bar hangs over the composer, so it lives on the screen
                itself: inside the board pane it would be clipped at the seam, which
                cut it off entirely (the pane is exactly as tall as the board). */}
            <QuickDictationHost />
          </>
        )}

        <ConnectSheet
          open={connectOpen}
          onOpenChange={setConnectOpen}
          initialMode={connectMode}
          initialUrl={connection.url}
          initialToken={connection.token}
          status={status}
          error={connection.error}
          onConnect={(config) => {
            connectionState.configureConnection(config)
            setConnectOpen(false)
          }}
        />

        <AwayFromHomeSheet
          open={awayFromHomeOpen}
          onClose={() => setAwayFromHomeOpen(false)}
          onSetUpCloudSync={() => {
            setAwayFromHomeOpen(false)
            router.push('/settings/cloud')
          }}
        />

        <LaunchSheetPortal
          ref={launchSheetRef}
          workspaces={newChatMenuItems}
          targets={spawnTargets}
          onOpenLaunched={openPendingChat}
          onStopSource={(commands, id, rows) => {
            void stopSessionWithFeedback(commands, id, rows, openCloseReason)
          }}
        />

        <OwnerStatusSheet open={ownerStatusOpen} onOpenChange={setOwnerStatusOpen} />
        <SavedSheet open={savedOpen} onOpenChange={setSavedOpen} />
        {fleetPanel ? (
          <FleetSheet
            key={fleetPanel}
            panel={fleetPanel}
            lanes={slotLanes}
            sessions={sessionRows}
            preferredSessionId={effectiveTargetId ?? defaultChat.sessionId}
            preferredMachineId={effectiveSession?.machine_id ?? undefined}
            onClose={closeFleetPanel}
            onOpenSession={onOpenSession}
          />
        ) : null}
        {slotLane && slotsEditor ? (
          <SlotsSheet
            key={slotsEditor.visit}
            lane={slotLane}
            tasks={slotTasks}
            sessions={sessionRows}
            seatNumber={slotsEditor.seatNumber}
            open={slotsEditor.open}
            onClose={closeSlotsEditor}
            onOpenTask={(id) => {
              closeSlotsEditor()
              openTask(id)
            }}
            onOpenSession={(id) => {
              closeSlotsEditor()
              onOpenSession(id)
            }}
          />
        ) : null}
      </div>
    </AgentPauseProvider>
  )
})

const Swift = iOS
const DEMO_BANNER_INSET = 46
const DEMO_PAIR_BUTTON = { buttonStyle: 'borderedProminent', controlSize: 'small', tint: systemColor.systemBlue } as const
const DEMO_EXIT_BUTTON = { buttonStyle: 'plain', controlSize: 'small', foregroundStyle: systemColor.secondaryLabel } as const

// how long after hiding the list a closing Duo can take to send the app away
const FOLD_LEAVE_MS = 1500
type SplitVisibility = NonNullable<ComponentProps<typeof Swift.NavigationSplitView>['columnVisibility']>
// a menu trigger hosted in the shell's toolbar, square like the system's own items.
// the native sidebar's selected cell: secondarySystemFill in a rounded rect
// inset from the column edges (DuoReference capture), here level with the
// group headers so the capsule and its title line up with them. a two-line
// row keeps a gentler corner; the capsule reads only on the shorter child row.
const CLOSE_GRACE_MS = 2_500
const STUCK: OverviewCardMarks = { isStuck: true }
const PARKED: OverviewCardMarks = { isParked: true }

function withoutId(ids: ReadonlySet<string>, id: string) {
  const next = new Set(ids)
  next.delete(id)
  return next
}

// an iPad split's sidebar marks its selected row as a native sidebar does: an inset rounded fill
const SPLIT_SIDEBAR_ROWS = {
  inset: 18,
  radius: 12,
  childRadius: 20,
  selectedFill: (scheme: 'light' | 'dark') => (scheme === 'dark' ? 'rgba(120,120,128,0.32)' : 'rgba(120,120,128,0.16)'),
}
// a phone list marks no selected row, so its text runs at the system's 16 point margin
const PHONE_SIDEBAR_ROWS = { ...SPLIT_SIDEBAR_ROWS, inset: 8 }
const TOOLBAR_SLOT_SIZE = 36
const NAV_BAR_HEIGHT = 54
const SHELL_SPLIT = { flex: 1 }
const DUO_LIST_WIDTH = { min: 300, ideal: 330, max: 560 }

const logoImage = style({ display: 'block', width: 30, height: 20, objectFit: 'contain' })
const logoUpdating = style(logoImage, { opacity: 0.45 })
const inlineLogoImage = style({ display: 'block', width: 58, height: 32, marginTop: 4, objectFit: 'contain' })
const inlineLogoUpdating = style(inlineLogoImage, { opacity: 0.45 })

const LOGO_SLOT_WIDTH = 44

const logoSlot = style(row, {
  width: LOGO_SLOT_WIDTH,
  height: TOOLBAR_SLOT_SIZE,
  alignItems: 'center',
  justifyContent: 'center',
})
const retroLogoSlot = style(logoSlot, {
  position: 'relative',
  width: RETRO_NAV_CONTROL_SIZE,
  height: RETRO_NAV_CONTROL_SIZE,
})

const inlineLogoHeaderRow = style(row, {
  height: '100%',
  paddingLeft: 'var(--c-space-3)',
  paddingBottom: 14,
  alignItems: 'center',
  justifyContent: 'flex-start',
})

const inlineLogoSlot = style(row, {
  position: 'relative',
  height: 42,
  minWidth: 58,
  alignItems: 'center',
  justifyContent: 'flex-start',
})

