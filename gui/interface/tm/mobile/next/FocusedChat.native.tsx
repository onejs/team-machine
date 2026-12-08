import { deliverReply } from '../../replyDelivery'
import { resolvedPendingSessionId, usePendingSessionLaunch, useResolvedPendingSessionId } from '~/features/tm/pendingSessionLaunch'
import { chatHistoryBack, chatHistoryForward, recordChatVisit } from '../mobileChatHistory'
import { type Href, One, type ScrollHandle, type SFSymbolName, Stack, useHeaderHeight, useIsFocused, useNavigation, useRouter, useSafeAreaCornerRadius, useSystemScheme, style, systemColor } from 'one'
import { Skinned } from 'one/skin'
import { ChromeDisplayBezel, ChromeDockShell } from '~/interface/skins/ChromeBezelOverlay'
import { useAppSkinGround, useAppSkinId, useDeviceTiltValues } from '~/interface/skins/skinPref'
import { RETRO_BAR_TEXT } from '~/interface/skins/skinTokens'
import { RETRO_CONTROL_SIZE } from '../../RetroTimelineChrome'
import { headerBackOptions } from '../../HeaderKey.native'
import { barSkinOf, ShellTabBarFrame, ShellTabButton, shellTabRow, ShellTabWell, TAB_ROW_HEIGHT } from './ShellTabBar'
import { ease } from '../../ease'
import { useLatestRef, useStableCallback } from '../../useStableCallback'
import {
  getMainChatOrder,
  mainChatReturnSelection,
  nextChatSessionId,
  RIGHT_EDGE_SWIPE_ACTIVATE_X,
  RIGHT_EDGE_SWIPE_FAIL_Y,
  RIGHT_EDGE_SWIPE_HORIZONTAL_RATIO,
  RIGHT_EDGE_SWIPE_ZONE,
  rightEdgeSwipeCommitThreshold,
  rightEdgeSwipeShouldCommit,
} from '../mainChatOrder'
import { markChatMilestone } from '~/features/tm/perfProbe'
import { hideLaunchSplash } from '~/features/tm/launchSplash'
import { useSize } from '~/interface/useSize'
import { ChatsStartup } from './ChatsStartup'
import { openChat as openChatState, openFocusedChat } from './openFocusedChat'
import { preparePhoneChatCard, usePhoneChatRead } from '../mobileChatOpenIntent'
import { uiState } from '../../uiState'
import { Activity, createContext, forwardRef, memo, type ReactNode, type RefObject, startTransition, useCallback, useContext, useDeferredValue, useEffect, useId, useImperativeHandle, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { column, cover, fill, row, textSize } from '~/interface/layout'
import '../../floating-pip.css'
import { useWindowSize } from 'one'
import { Portal, PortalHost } from '~/interface/platform/overlayPortals'
import { overlayAbsoluteFill } from '~/interface/platform/overlayAbsoluteFill'
import { useSafeAreaInsets } from 'one'
import * as UI from 'one/ui'
import { Gestures, useGesture } from 'one/gestures'
import { Values, useValue } from 'one/values'
import { iOS } from 'one/ios'
import { selectSessionActivity } from '~/features/session/timelineModel'
import { useTaskAssignments } from '~/features/tasks/useTasks'
import { useFixtureRows } from '~/features/tm/conformanceScenarioContext'
import { sessionById } from '~/features/tm/data/session/queries'
import { usePendingSessionChanges, withPendingSessionChanges } from '~/features/tm/pendingSessionChanges'
import { useSingularQueryWithEquality } from '~/features/tm/zeroClient'
import { useMachineConfigCatalogGlobals } from '~/features/workspace/useWorkspace'
import {
  useSessionActivity,
  useSessionConversationLoaded,
  useTeamMachineCommands,
  useTeamMachineConnected,
  useTeamMachineConnection,
  useTeamMachineConversation,
  useTeamMachineRosterSession,
  useTeamMachineSessions,
  useTeamMachineSessionsReader,
  useTeamMachineSessionsSelector,
  useTeamMachineBoardRowData,
  useTeamMachineProjectWorktreeRows,
  useTeamMachineMachineRows,
  useTeamMachineMachineRowsSelector,
  useTeamMachineSessionCommitCount,
  useTeamMachineSessionDiffFileCount,
  type TeamMachineSessions,
} from '~/features/tm/store'
import { navigateBack } from '../navBack'
import { hasTerminal, isLive, isTerminalOnly, isWorker, SESSION_STOPPING, sessionStatus } from '~/features/tm/sessionView'
import { spawnIntentForSession } from '~/features/tm/spawnModel'
import type { ActivityItem } from '~/features/tm/types'
import type { ApiDockItem } from '~/features/tm/api'
import { teamMachineZeroSchema, type MachineRow, type SessionRow, type TaskAssignmentRow } from '~/features/tm/zeroSchema'
import { addQueuedTask } from '../../taskQueue'
import { markTerminalFlip } from '~/features/tm/perfProbe'
import { Terminal } from '~/interface/icons/lucide'
import { composerCornerButton, composerCornerButtonOn } from './composerCornerButton'
import { OverviewGrid } from '../../OverviewGrid'
import { useNeedsAttention } from '../../useNeedsAttention'
import { buildOverview, compactMachineLabels, overviewMachines, sessionHeaderIdentity, sessionMetaCard, type OverviewCard, type OverviewMachine } from '../../overviewModel'
import { SessionRowMeta } from '../../SessionRowMeta'
import { ChatHeaderMetaChip } from '../ChatHeaderMetaChip'
import { useSharedMobileComposerOccupiedHeight, useSharedMobileComposerSurface } from '../../SharedMobileComposer'
import { useOtaWhatsNewOpen } from '~/interface/platform/ota-update-notification'
import { sessionDisplaySlug, sessionDisplayTitle } from '../../workspaceModel'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { sessionMenuActions, resumeSessionWithFeedback } from '../../sessionMenuActions'
import { useFloatingPip, usePipSheetAvoidance } from '../../FloatingPip'
import { MiniToastSheetViewport, useMiniToastBottomOffset } from '../MiniToast'
import { OverviewMoreMenu } from '../overview/OverviewMoreMenu'
import { useOverviewAgentPresentations } from '../overview/useOverviewAgentPresentations'
import { useOverviewWorkflowRun } from '../overview/useOverviewWorkflowRun'
import type { OverviewEmptyProject } from '../../overviewGridNativeTypes'
import { emptyBoardProjects } from '../useSpawnMenuItems'
import { useStableMenuActions, useStableValue } from '../useStableMenuActions'
import { SESSION_TITLE_LINES_HEIGHT, SessionTitleMenu, type SessionMenuContent } from '../SessionTitleMenu'
import { AgentInfoCard, type InfoCardOrigin, type InfoCardPull } from './AgentInfoCard'
import { ChatHeaderGlass } from './ChatHeaderGlass'
import { SiblingSheetHost, type SiblingSheetHandle, openLaunchedChat, useSpawnMenuItems } from '../SiblingSheetHost.native'
import { BoardTasks } from './BoardTasks.native'
import { BoardActivity, BoardAttachments, BoardSettings } from './BoardChatPanes.native'
import type { ChatBoardTarget } from '../RecentSharesRow'
import { SlotsSheet } from './SlotsSheet.native'
import { useStaffedLanes } from '../../useStaffedLanes'
import { CodeView } from './CodeView.native'
import { FeedList, type FeedFilter } from './FeedList.native'
import { Dashboard } from './Dashboard.native'
import { useOverviewSort } from '../overviewSortPref'
import { ClosedSessionTail } from '../ClosedSessionTail'
import { SessionFeed } from '../SessionFeed'
import { FocusedChatTerminal } from './FocusedChatTerminal.native'
import { setMainSurfacePref, useMainSurfacePref } from '~/features/session/mainSurfacePref'
import { markSessionViewed, readSessionViewCursors, useSessionViewCursorsHydrated } from '../sessionViewCursor'
import { nowMs } from '~/features/tm/now'
import { settleAttention } from '../../useNeedsAttention'
import { useBoardCards } from '../useBoardCards'
import { AgentPauseProvider, type AgentPauseCard } from '../../agentPause'
import { pendingChatRequest, useChatNoticesTail, withoutRequestRow, type ChatRequest } from '../../ChatRequest'

const cornerControlsRow = style(row, { alignItems: 'center' })

// a receipt this close to the exit is the exit itself

const Swift = iOS
const keepPresented = () => {}
const StartupDockLayout = createContext<(() => void) | undefined>(undefined)
// the minimized board is the dock: a row of sf symbols with no drag indicator.
// in a chat the sheet rests here instead of closing, the chat stays usable
// above it, and a pull up peeks at the open view. the detent ends under the
// icons so the view's content does not show at rest.
const VIEW_BAR_HEIGHT = 44
// the top bars sit about half as far from the content below
// them as they did, on the chat and on the main screen alike.
const SHEET_BAR_TOP = 5
const SHEET_BAR_BOTTOM = 4
const BOARD_MIN_HEIGHT = SHEET_BAR_TOP + VIEW_BAR_HEIGHT + SHEET_BAR_BOTTOM
// the dock: the board's views, in the home tab bar's order, and any
// configured agent's live session. the chat itself needs no icon: a view opens
// in the sheet, and tapping the open view's icon again closes it back to the
// chat. an agent swaps the chat to its session.
// engine.yaml's presentation.dock sets the items, their order and symbols; with
// none configured the dock is the built-in views.
const DOCK_VIEWS: Record<string, { label: string; symbol: string; selectedSymbol?: string }> = {
  sessions: { label: 'All sessions', symbol: 'list.bullet' },
  feed: { label: 'Feed', symbol: 'newspaper', selectedSymbol: 'newspaper.fill' },
  machines: { label: 'Dashboard', symbol: 'gauge.with.dots.needle.67percent' },
  tasks: { label: 'Tasks', symbol: 'checklist' },
  code: { label: 'Code', symbol: 'chevron.left.forwardslash.chevron.right' },
  activity: { label: 'Activity', symbol: 'bolt.horizontal', selectedSymbol: 'bolt.horizontal.fill' },
  attachments: { label: 'Attachments', symbol: 'paperclip' },
  settings: { label: 'Settings', symbol: 'slider.horizontal.3' },
}
type BoardView = 'sessions' | 'feed' | 'machines' | 'tasks' | 'code' | 'activity' | 'attachments' | 'settings'
const BUILT_IN_DOCK: ApiDockItem[] = (Object.keys(DOCK_VIEWS) as BoardView[]).map((view) => ({ view }))
const AGENT_SYMBOL = 'person.crop.circle'
const AGENT_SELECTED_SYMBOL = 'person.crop.circle.fill'
export type DockEntry = { key: string; label: string; symbol: string; selectedSymbol?: string } & (
  | { view: BoardView }
  | { sessionId: string }
)
const EMPTY_PAUSE_CARDS: readonly AgentPauseCard[] = []
const EMPTY_PARENTS: { id: string; title: string }[] = []
// the sheet's detent excludes the bottom safe area: the composer rests on the
// sheet's top, which is that detent plus the safe area above the window's
// bottom. it takes the floating sheet's own side inset so the two edges
// line up.
const COMPOSER_SIDE_INSET = 12
// a window this wide (the iPhone Duo unfolded, a phone in landscape) holds the
// board as a sidebar beside the chat instead of a sheet under it, the way a
// native split view does. the sidebar takes a reading column's width.
const SIDEBAR_MIN_WINDOW = 600
const SIDEBAR_WIDTH = 320
const BOARD_MIN = { height: BOARD_MIN_HEIGHT } as const
const BOARD_DETENTS = [BOARD_MIN, 'medium', 'large'] as const
type BoardDetent = (typeof BOARD_DETENTS)[number]
// the native sheet reports its height detent as a fresh object, so map it back
// to BOARD_MIN; the identity checks below treat the minimized board as BOARD_MIN.
const canonicalDetent = (detent: BoardDetent): BoardDetent =>
  typeof detent === 'object' && detent.height === BOARD_MIN_HEIGHT ? BOARD_MIN : detent

// the board's height, view and feed filter, kept across launches
// (specs/mobile-ui-state.md). the first chat a launch shows takes them back;
// a chat opened after that starts with the board down on the same filter.
type SavedBoard = { detent: 'min' | 'medium' | 'large'; view: BoardView; feedFilter: FeedFilter }
type StoredBoard = Omit<SavedBoard, 'feedFilter'> & { feedFilter: FeedFilter | 'shares' | 'agents' }
const DEFAULT_BOARD: SavedBoard = { detent: 'min', view: 'sessions', feedFilter: 'chat' }
const FEED_FILTER_IDS = ['all', 'chat', 'needs-you', 'shares', 'agents', 'saved'] as const
const savedBoard = uiState<StoredBoard>('board', DEFAULT_BOARD, (stored): stored is StoredBoard => {
  const board = stored as StoredBoard | null
  return !!board &&
    typeof board === 'object' &&
    ['min', 'medium', 'large'].includes(board.detent) &&
    Object.hasOwn(DOCK_VIEWS, board.view) &&
    FEED_FILTER_IDS.includes(board.feedFilter)
})
let boardRestored = false
function takeSavedBoard(): SavedBoard {
  const stored = savedBoard.get()
  const filter = stored.feedFilter
  const feedFilter = filter === 'chat' || filter === 'needs-you' ? filter : 'all'
  const board = { ...(boardRestored ? DEFAULT_BOARD : stored), feedFilter } satisfies SavedBoard
  boardRestored = true
  return board
}
const EMPTY_ACTIVITY: ActivityItem[] = []
// the floating capsule's two lines plus its vertical padding and gap.
// the capsule's padding plus the room under it, around its stacked lines.
const CAPSULE_CHROME = 13
const CAPSULE_RADIUS = 14

const chatSessionColumns = (Object.keys(teamMachineZeroSchema.tables.session.columns) as (keyof SessionRow)[])
  .filter((column) => column !== 'last_action' && column !== 'last_action_ts_ms')

function sameFocusedChatSession(previous: SessionRow | undefined, next: SessionRow | undefined) {
  if (!previous || !next) return false
  // tool updates leave the idle age unchanged when it has a state-change time.
  return (previous.last_action_ts_ms === next.last_action_ts_ms ||
    (sessionStatus(next) === 'idle' && !!next.last_state_change_ms)) &&
    chatSessionColumns.every((column) => previous[column] === next[column])
}

function useFocusedChatSession(id: string) {
  const fixture = useFixtureRows()
  const [session] = useSingularQueryWithEquality<SessionRow, { id: string }>(
    sessionById,
    { id },
    { enabled: !fixture, ttl: '1m' },
    sameFocusedChatSession,
  )
  const pending = usePendingSessionChanges()
  return useMemo(() => fixture
    ? fixture.sessions.find((row) => row.id === id)
    : session && withPendingSessionChanges([session], pending)[0], [fixture, id, pending, session])
}

// the redesign's full-screen chat (plans/mobile-telegram-native.md). with the
// chat layout preference on 'focused', the overview list is the home screen and
// a tapped session pushes this screen on the native stack (session/[id]), so
// back is the system edge swipe. the overview's own composer floats on glass
// under the overview chat's header capsule, and the board rests under the chat
// in a native sheet. switching chats from the sheet swaps this screen in place
// instead of pushing another one.

export function FocusedChatScreen({ routeId }: { routeId: string }) {
  const router = useRouter()
  const isFocused = useIsFocused()
  const startup = useContext(ChatsStartup) !== 'ready'
  const [selection, setSelection] = useState({ routeId, id: routeId })
  const openId = selection.routeId === routeId ? selection.id : routeId
  if (selection.routeId !== routeId) setSelection({ routeId, id: routeId })
  const setOpenId = useCallback((id: string) => {
    setSelection((previous) => previous.routeId === routeId ? { routeId, id } : previous)
  }, [routeId])
  const [initialBoard] = useState(takeSavedBoard)
  const [detent, setDetent] = useState<BoardDetent>(initialBoard.detent === 'min' ? BOARD_MIN : initialBoard.detent)
  const navigation = useNavigation()
  const [view, setView] = useState<BoardView>(initialBoard.view)
  // keep the feed filter when lowering the board unmounts its panes.
  const [feedFilter, setFeedFilterState] = useState<FeedFilter>(initialBoard.feedFilter)
  useEffect(() => {
    if (isFocused) savedBoard.set({ detent: typeof detent === 'object' ? 'min' : detent, view, feedFilter })
  }, [detent, feedFilter, isFocused, view])
  const setFeedFilter = useCallback((next: FeedFilter) => {
    startTransition(() => setFeedFilterState(next))
  }, [])
  const window = useWindowSize()
  const wantsSidebar = window.width >= SIDEBAR_MIN_WINDOW
  const [sidebar, setSidebar] = useState(isFocused && wantsSidebar)
  // keep covered routes at their last visible layout during rotation.
  if (isFocused && sidebar !== wantsSidebar) setSidebar(wantsSidebar)
  const [dockReady, setDockReady] = useState(One.platform !== 'ios')
  useEffect(() => {
    markChatMilestone(routeId, 'mounted')
    const frame = requestAnimationFrame(() => {
      markChatMilestone(routeId, 'firstFrame')
      // keep sheet setup out of the chat's initial render.
      startTransition(() => setDockReady(true))
    })
    return () => cancelAnimationFrame(frame)
  }, [routeId])
  const pendingLaunch = usePendingSessionLaunch(openId)
  const resolvedOpenId = useResolvedPendingSessionId(openId)
  const { setSelectedSessionId } = useTeamMachineCommands()
  const feedId = pendingLaunch && !pendingLaunch.projected ? undefined : resolvedOpenId
  useLayoutEffect(() => {
    if (isFocused) setSelectedSessionId(feedId, One.platform === 'ios')
  }, [feedId, isFocused, setSelectedSessionId])
  const byId = useFocusedChatSession(resolvedOpenId)
  const { projectRows, worktreeRows } = useTeamMachineProjectWorktreeRows()
  const presentations = useOverviewAgentPresentations(useMachineConfigCatalogGlobals().rows)
  const rosterSession = useTeamMachineRosterSession(byId ? undefined : resolvedOpenId)
  // the launch row keeps the composer mounted while the daemon id replaces the placeholder.
  const open = byId ?? rosterSession ?? pendingLaunch?.session
  const header = useMemo(
    () => open && sessionHeaderIdentity(open, projectRows, worktreeRows, presentations),
    [open, projectRows, worktreeRows, presentations],
  )
  const headerTitle = header?.title
  const headerTreeLabel = header?.treeLabel
  const readRosterSessions = useTeamMachineSessionsReader()
  // resolve the right-edge peek target lazily when the swipe begins so open
  // chats hold no fleet-wide session subscription while reading or scrolling.
  const resolveNextChat = useStableCallback((): NextChatPreview | undefined => {
    const rows = readRosterSessions()
    const liveIds = new Set<string>()
    for (const row of rows) {
      if (isLive(row) && row.state !== SESSION_STOPPING) liveIds.add(row.id)
    }
    const mainOrder = getMainChatOrder()
    const filteredOrder = mainOrder.filter((id) => liveIds.has(id))
    const order = filteredOrder.length > 0 ? filteredOrder : [...liveIds]
    const nextId = nextChatSessionId(resolvedOpenId, order, NO_CARDS)
    const nextSession = nextId ? rows.find((row) => row.id === nextId) : undefined
    if (!nextSession) return undefined
    const { title, treeLabel: subtitle } = sessionHeaderIdentity(
      nextSession, projectRows, worktreeRows, presentations,
    )
    const summary = nextSession.latest_summary_headline?.trim() ?? ''
    return { sessionId: nextSession.id, title, subtitle, summary }
  })
  // the open chat only reads pause control for its own session; full-board pause
  // cards mount inside NextBoardExpanded when the sheet is actually raised.
  const openPauseCards = useMemo<readonly AgentPauseCard[]>(
    () =>
      open && open.state !== SESSION_STOPPING
        ? [{ sessionId: open.id, title: headerTitle ?? sessionDisplayTitle(open), session: open }]
        : EMPTY_PAUSE_CARDS,
    [open, headerTitle],
  )
  const scheme = useSystemScheme() === 'dark' ? 'dark' : 'light'
  const skinId = useAppSkinId()
  const isChrome = skinId === 'chrome'
  const isRetro = skinId === 'retro'
  // chrome, retro and hardware draw their own resting dock and raise the board as a plain sheet
  const barSkin = barSkinOf(skinId)
  const customDock = isChrome || !!barSkin
  const ground = useAppSkinGround(scheme) ?? systemColor.systemBackground
  const insets = useSafeAreaInsets()

  const visibleChatId = isFocused && open ? resolvedOpenId : undefined
  useEffect(() => {
    if (!visibleChatId) return
    recordChatVisit(visibleChatId)
    mainChatReturnSelection.setActiveId(visibleChatId)
  }, [visibleChatId])
  // a reload reopens this chat; leaving it (back, a swipe) forgets it. only a
  // removal clears it, never an unmount, which a reload's teardown also runs.
  const restorableChatId =
    isFocused && !resolvedOpenId.startsWith('pending-session-')
      ? resolvedOpenId
      : undefined
  useEffect(() => {
    if (restorableChatId) openChatState.set(restorableChatId)
  }, [restorableChatId])
  const openIdRef = useLatestRef(resolvedOpenId)
  const clearRestoredChat = useCallback(() => {
    if (openChatState.get() === openIdRef.current) openChatState.set('')
  }, [openIdRef])
  useEffect(() => navigation.addListener('beforeRemove', clearRestoredChat), [navigation, clearRestoredChat])
  // switching chats from the bottom board sheet swaps this screen cleanly in place;
  // tapping an @mention, fleet link, or parent inside the chat pushes onto the native stack.
  const switchChat = useCallback((id: string) => {
    void One.Haptics.selection()
    setDetent(BOARD_MIN)
    startTransition(() => setOpenId(id))
  }, [setOpenId])
  const openChat = useCallback((id: string) => {
    void One.Haptics.selection()
    setDetent(BOARD_MIN)
    if (!sidebar) {
      if (id !== openIdRef.current) openFocusedChat(id)
      return
    }
    startTransition(() => setOpenId(id))
  }, [openIdRef, setOpenId, sidebar])
  const closeChat = useCallback(() => {
    clearRestoredChat()
    navigateBack(router)
  }, [clearRestoredChat, router])
  // the period's bordered back key in place of the system's glass one
  const retroChatHeader = useMemo(() => headerBackOptions('retro', closeChat, 'Timeline'), [closeChat])
  useEffect(() => {
    if (isFocused && openId.startsWith('pending-session-') && !pendingLaunch) closeChat()
  }, [closeChat, isFocused, openId, pendingLaunch])
  const navigateChat = useCallback((direction: 'back' | 'forward') => {
    void One.Haptics.selection()
    // a chat closed since it was visited drops out of the way back, and a
    // launch recorded under its pending id resolves to the chat it became.
    const reachable = (id: string) => {
      const resolved = resolvedPendingSessionId(id)
      return resolved !== openIdRef.current && readRosterSessions().some((row) => row.id === resolved)
    }
    const step = direction === 'back' ? chatHistoryBack : chatHistoryForward
    let previous = step()
    while (previous && !reachable(previous)) previous = step()
    if (!previous) {
      if (direction === 'back') closeChat()
      return
    }
    setDetent(BOARD_MIN)
    startTransition(() => setOpenId(resolvedPendingSessionId(previous)))
  }, [closeChat, openIdRef, readRosterSessions, setOpenId])
  const backChat = useCallback(() => navigateChat('back'), [navigateChat])
  const forwardChat = useCallback(() => navigateChat('forward'), [navigateChat])
  // a footer chip raises the drawer on its view. the agents chip opens the
  // session list on the chat's own family, the open chat in the middle; any
  // dock icon brings the whole list back. each open is a new visit, so the
  // list centers the chat again.
  const [familyVisit, setFamilyVisit] = useState(0)
  const openBoard = useCallback((target: ChatBoardTarget) => {
    startTransition(() => {
      setDetent('medium')
      if (target === 'family') {
        setFamilyVisit((visit) => visit + 1)
        setView('sessions')
      } else {
        setFamilyVisit(0)
        setView(target)
      }
    })
  }, [])
  const lowerBoard = useCallback(() => setDetent(BOARD_MIN), [])
  const showChat = useCallback(() => {
    void One.Haptics.selection()
    lowerBoard()
  }, [lowerBoard])
  // a view's icon raises the resting sheet to medium, the open view's icon
  // lowers it again, and another view's keeps the sheet's height.
  const selectView = useCallback(
    (next: BoardView) => {
      void One.Haptics.selection()
      // raise the sheet on the selected pane in the same commit.
      startTransition(() => {
        setDetent((current) => (current !== BOARD_MIN && next === view ? BOARD_MIN : current === BOARD_MIN ? 'medium' : current))
        setFamilyVisit(0)
        setView(next)
      })
    },
    [view],
  )
  // handoff and child sessions open in the shared sibling sheet. on phones the
  // sheet nests inside the board sheet's content: a second SwiftUI sheet beside
  // the presented board never presents (UIKit drops it and the binding syncs
  // back to closed), while a nested one stacks over it.
  // keep spawn-target calculation out of initial chat open: LazySiblingSheet
  // mounts useSpawnMenuItems only when a launch/handoff/child sheet is opened.
  const siblingSheetRef = useRef<SiblingSheetHandle>(null)
  const siblingSheetKey = useId()
  const siblingSheet = useMemo(() => (
    <LazySiblingSheetHost
      key={siblingSheetKey}
      ref={siblingSheetRef}
      defaultSourceSessionId={resolvedOpenId}
    />
  ), [resolvedOpenId, siblingSheetKey])
  // yield while a modal sheet (What's New) is up so the dock never presents on
  // top of it and buries it at opacity 0.
  const whatsNewOpen = useOtaWhatsNewOpen()
  // the dock stays put under an open pip: the deck stops at its top instead.
  const dockShown = !sidebar && (startup || dockReady) && isFocused && !whatsNewOpen
  usePipSheetAvoidance((barSkin ? TAB_ROW_HEIGHT[barSkin] : BOARD_MIN_HEIGHT) + insets.bottom, dockShown)
  const [composerLaidOut, setComposerLaidOut] = useState(false)
  const [dockLaidOut, setDockLaidOut] = useState(false)
  const onComposerLayout = useCallback(() => setComposerLaidOut(true), [])
  const onDockLayout = useCallback(() => setDockLaidOut(true), [])
  useEffect(() => {
    if (!startup || !isFocused || !composerLaidOut || (dockShown && !dockLaidOut)) return
    const frame = requestAnimationFrame(hideLaunchSplash)
    return () => cancelAnimationFrame(frame)
  }, [composerLaidOut, dockLaidOut, dockShown, isFocused, startup])

  // the pushed chat sits outside the overview, so it holds its own pause state
  // for the chat's composer.
  return (
    <AgentPauseProvider cards={openPauseCards}>
      <div {...(sidebar ? splitPage : coverPage)} style={sidebar ? { backgroundColor: ground } : undefined}>
        {sidebar ? (
          <div {...sidebarFrame} style={{ paddingTop: insets.top }}>
            <NextBoardHost
              openId={resolvedOpenId}
              onOpen={openChat}
              view={view}
              feedFilter={feedFilter}
              onFeedFilter={setFeedFilter}
              minimized={false}
              sidebar
              familyVisit={familyVisit}
              onSelectView={(next) => {
                setFamilyVisit(0)
                setView(next)
              }}
              onShowChat={showChat}
              siblingSheetRef={siblingSheetRef}
            />
          </div>
        ) : null}
        <NextChat
          session={open}
          sessionId={resolvedOpenId}
          readRows={readRosterSessions}
          projectRows={projectRows}
          dockReady={dockReady}
          onComposerLayout={startup ? onComposerLayout : undefined}
          headerTitle={headerTitle}
          headerTreeLabel={headerTreeLabel}
          resolveNextChat={resolveNextChat}
          ground={ground}
          onBack={closeChat}
          onBackChat={backChat}
          onForwardChat={forwardChat}
          onSwitch={switchChat}
          onOpenBoard={openBoard}
          onOpen={openChat}
          sidebarWidth={sidebar ? SIDEBAR_WIDTH : undefined}
          siblingSheetRef={siblingSheetRef}
        />
        {sidebar && siblingSheet}
      </div>
      {dockShown && isChrome && detent === BOARD_MIN ? (
        <div
          style={{
            position: 'absolute',
            left: 14,
            right: 14,
            bottom: Math.max(insets.bottom - 12, 16),
            zIndex: 4,
          }}
        >
          <ChromeDockShell
            testID="chrome-chat-dock"
            style={{
              paddingTop: 5,
              paddingBottom: 5,
              paddingLeft: 10,
              paddingRight: 10,
            }}
          >
            <StartupDockLayout.Provider value={startup ? onDockLayout : undefined}>
              <NextBoardMinimized
                openId={resolvedOpenId}
                view={view}
                onOpen={switchChat}
                onSelectView={selectView}
                onShowChat={showChat}
                flush
              />
            </StartupDockLayout.Provider>
          </ChromeDockShell>
        </div>
      ) : null}
      {dockShown && barSkin && detent === BOARD_MIN ? (
        <ShellTabBarFrame skin={barSkin} bottom={insets.bottom} zIndex={4}>
          <StartupDockLayout.Provider value={startup ? onDockLayout : undefined}>
            <NextBoardMinimized
              openId={resolvedOpenId}
              view={view}
              onOpen={switchChat}
              onSelectView={selectView}
              onShowChat={showChat}
              flush
            />
          </StartupDockLayout.Provider>
        </ShellTabBarFrame>
      ) : null}
      {isRetro ? <Stack.Screen options={retroChatHeader} /> : null}
      {isChrome ? <ChromeDisplayBezel /> : null}
      {dockShown && (!customDock || detent !== BOARD_MIN) ? (
        <Swift.Sheet
          key={customDock ? 'custom' : 'glass'}
          // reset on unmount also clears the dimming view on older native builds.
          isPresented={customDock ? detent !== BOARD_MIN : true}
          onIsPresentedChange={
            customDock
              ? (presented) => {
                  if (!presented) setDetent(BOARD_MIN)
                }
              : keepPresented
          }
          presentationDetents={customDock ? (['medium', 'large'] as const) : BOARD_DETENTS}
          selectedDetent={customDock ? (detent === BOARD_MIN ? 'medium' : detent) : detent}
          onSelectedDetentChange={(next) => setDetent(canonicalDetent(next as BoardDetent))}
          interactiveDismissDisabled={!customDock}
          presentationBackground={barSkin ? ground : undefined}
          // the raised hardware board squares its corners to the console's panels
          presentationCornerRadius={barSkin === 'hardware' ? 12 : undefined}
          presentationBackgroundInteraction={customDock ? undefined : { enabledUpThrough: BOARD_MIN }}
          presentationDragIndicator="hidden"
          presentationContentInteraction="scrolls"
        >
          <StartupDockLayout.Provider value={startup ? onDockLayout : undefined}>
            <NextBoardHost
              openId={resolvedOpenId}
              onOpen={switchChat}
              view={view}
              feedFilter={feedFilter}
              onFeedFilter={setFeedFilter}
              onFeedOpened={lowerBoard}
              minimized={detent === BOARD_MIN}
              familyVisit={familyVisit}
              onSelectView={selectView}
              onShowChat={showChat}
              siblingSheetRef={siblingSheetRef}
            />
          </StartupDockLayout.Provider>
          {siblingSheet}
          <MiniToastSheetViewport raised={detent !== BOARD_MIN} />
        </Swift.Sheet>
      ) : null}
    </AgentPauseProvider>
  )
}

type NextChatPreview = {
  sessionId: string
  title: string
  subtitle: string
  summary: string
}

type NumberValue = ReturnType<typeof useValue<number>>

function createRightEdgeGesture({
  edgePullTranslationX,
  edgePullX,
  readEdgeBounds,
  beginEdgePeek,
  updateEdgeReady,
  commitNextChat,
  cancelEdgePeek,
}: {
  edgePullTranslationX: NumberValue
  edgePullX: NumberValue
  readEdgeBounds: () => {
    windowWidth: number
    surfaceWidth: number
    topSafeY: number
    bottomSafeY: number
    nextId: string | undefined
  }
  beginEdgePeek: () => void
  updateEdgeReady: (ready: boolean) => void
  commitNextChat: (targetId: string, width: number) => void
  cancelEdgePeek: () => void
}) {
  let start: { x: number; y: number } | null = null
  let initialDx = 0
  let committed = false
  let active = false
  return Gestures.pan({
    manualActivation: true,
    cancelsTouchesInView: false,
    outputs: { translationX: edgePullTranslationX },
    onPointersBeforeStart: (batch, gesture) => {
      const touch = batch.pointers[0]
      if (batch.phase === 'up' || batch.phase === 'cancel' || !touch) {
        start = null
        gesture.fail()
        return
      }
      if (batch.phase === 'down') {
        if (batch.pointers.length > 1) {
          start = null
          gesture.fail()
          return
        }
        const bounds = readEdgeBounds()
        if (
          touch.windowX < bounds.windowWidth - RIGHT_EDGE_SWIPE_ZONE ||
          touch.windowY < bounds.topSafeY ||
          touch.windowY > bounds.bottomSafeY
        ) {
          start = null
          gesture.fail()
          return
        }
        start = { x: touch.windowX, y: touch.windowY }
        initialDx = 0
        return
      }
      if (!start) {
        gesture.fail()
        return
      }
      const dx = touch.windowX - start.x
      const dy = touch.windowY - start.y
      if (dx > 8 || (Math.abs(dy) > RIGHT_EDGE_SWIPE_FAIL_Y && Math.abs(dy) >= Math.abs(dx))) {
        start = null
        gesture.fail()
        return
      }
      if (dx <= -RIGHT_EDGE_SWIPE_ACTIVATE_X && Math.abs(dx) >= Math.abs(dy) * RIGHT_EDGE_SWIPE_HORIZONTAL_RATIO) {
        initialDx = dx
        gesture.activate()
      }
    },
    onStart: () => {
      active = true
      committed = false
      edgePullTranslationX.set(initialDx)
      void edgePullX.setSource(edgePullTranslationX)
      beginEdgePeek()
    },
    onChange: (event) => {
      if (!active) return
      const bounds = readEdgeBounds()
      if (!bounds.nextId) return
      updateEdgeReady(event.translation.x <= -rightEdgeSwipeCommitThreshold(bounds.surfaceWidth))
    },
    onEnd: (event, success) => {
      if (!active) return
      const bounds = readEdgeBounds()
      if (
        success &&
        bounds.nextId &&
        rightEdgeSwipeShouldCommit({
          dx: event.translation.x,
          velocityX: event.velocity.x,
          screenWidth: bounds.surfaceWidth,
        })
      ) {
        committed = true
        commitNextChat(bounds.nextId, bounds.surfaceWidth)
      }
    },
    onFinalize: () => {
      if (active && !committed) cancelEdgePeek()
      active = false
      committed = false
      start = null
      initialDx = 0
    },
  })
}

const EMPTY_MACHINE_ROWS: readonly MachineRow[] = []

function sameParentChain(
  prev: readonly { id: string; title: string }[],
  next: readonly { id: string; title: string }[],
): boolean {
  if (prev.length !== next.length) return false
  for (let i = 0; i < prev.length; i++) {
    if (prev[i]!.id !== next[i]!.id || prev[i]!.title !== next[i]!.title) return false
  }
  return true
}

const selectIdentityMachines = (rows: readonly MachineRow[]) => rows
const selectNoMachines = (): readonly MachineRow[] => EMPTY_MACHINE_ROWS
function sameBoardMachineRows(a: readonly MachineRow[], b: readonly MachineRow[]): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  return a.every((row, index) => {
    const other = b[index]!
    return row.machine_id === other.machine_id && row.label === other.label && row.role === other.role && row.online === other.online
  })
}

type ChatParentsSnapshot = {
  parents: readonly { id: string; title: string }[]
  parentOpenable: boolean
}
const EMPTY_PARENTS_SNAPSHOT: ChatParentsSnapshot = { parents: EMPTY_PARENTS, parentOpenable: false }
const selectNoParents = (): ChatParentsSnapshot => EMPTY_PARENTS_SNAPSHOT

function sameParentsSnapshot(a: ChatParentsSnapshot, b: ChatParentsSnapshot): boolean {
  return a.parentOpenable === b.parentOpenable && sameParentChain(a.parents, b.parents)
}

const ChatAgentInfoPortal = memo(function ChatAgentInfoPortal({
  origin,
  bounds,
  progress,
  pull,
  session,
  branchLabel,
  chip,
  menu,
  diffFileCount,
  onOpenDiff,
  onOpenSession,
  onDismissed,
}: {
  origin: InfoCardOrigin
  bounds: { left: number; width: number; height: number; bottom: number }
  progress: ReturnType<typeof useValue<number>>
  pull?: InfoCardPull
  session: SessionRow
  branchLabel: string
  chip: ReactNode
  menu: SessionMenuContent
  diffFileCount: number
  onOpenDiff: () => void
  onOpenSession: (id: string) => void
  onDismissed: () => void
}) {
  const { rows } = useTeamMachineSessions()
  const machineId = session.machine_id
  const selectMachineLabel = useCallback(
    (machines: readonly MachineRow[]) => {
      if (!machineId) return undefined
      const machine = machines.find((candidate) => candidate.machine_id === machineId)
      return machine?.label ?? compactMachineLabels(machines)[machineId]
    },
    [machineId],
  )
  const machineLabel = useTeamMachineMachineRowsSelector(selectMachineLabel)
  return (
    <Portal hostName="root" name="agent-info-card" style={infoLayer}>
      <AgentInfoCard
        origin={origin}
        bounds={bounds}
        progress={progress}
        pull={pull}
        session={session}
        sessions={rows}
        branchLabel={branchLabel}
        machineLabel={machineLabel}
        chip={chip}
        menu={menu}
        diffFileCount={diffFileCount}
        onOpenDiff={onOpenDiff}
        onOpenSession={onOpenSession}
        onDismissed={onDismissed}
      />
    </Portal>
  )
})

// keep live activity and conversation paging subscriptions isolated to the feed
// so incoming messages and stream updates never re-render NextChat's chrome.
const ConnectedSessionFeed = memo(function ConnectedSessionFeed({
  active,
  onOpenBoard,
  sessionId,
  groundColor,
  awaiting,
  showEmpty,
  sessionLive,
  sessionWorking,
  onAnswer,
  topInset,
  composerHeight,
  composerClearance,
  keyboardRestingLift,
  keyboardDockedComposerHeight,
  followComposerGrowth,
  quickReplies,
  tail,
  request,
}: {
  active: boolean
  onOpenBoard: (target: ChatBoardTarget) => void
  sessionId: string
  groundColor: string
  awaiting: SessionRow['awaiting_answer']
  showEmpty: boolean
  sessionLive: boolean
  sessionWorking: boolean
  onAnswer: (option: { label: string; index: number }) => void
  topInset: number
  composerHeight: number
  composerClearance: number
  keyboardRestingLift: number
  keyboardDockedComposerHeight: number
  followComposerGrowth: boolean
  quickReplies: string[] | undefined
  tail: ReactNode
  request: ChatRequest | undefined
}) {
  const conversation = useTeamMachineConversation()
  const phoneChatRead = usePhoneChatRead()
  const prepared = phoneChatRead?.sessionId === sessionId
  const reportPreparedLayout = useCallback(() => {
    preparePhoneChatCard(sessionId, 'ready')
  }, [sessionId])
  const sessionLoaded = useSessionConversationLoaded(sessionId)
  const animateOpening = One.platform === 'ios' && !sessionId.startsWith('pending-session-')
  const storedActivity = useSessionActivity(sessionId)
  const selected = conversation.conversationSessionId === sessionId
  const sessionActivity = useMemo(
    () =>
      withoutRequestRow(selectSessionActivity(
        storedActivity,
        prepared || selected ? conversation.immediateActivity : undefined,
      ) ?? EMPTY_ACTIVITY, request),
    [conversation.immediateActivity, prepared, request, selected, storedActivity],
  )
  return (
    <SessionFeed
      active={active}
      onOpenBoard={onOpenBoard}
      sessionId={sessionId}
      groundColor={groundColor}
      activity={sessionActivity}
      awaiting={awaiting}
      sessionLive={sessionLive}
      sessionWorking={sessionWorking}
      onAnswer={onAnswer}
      topInset={topInset}
      composerHeight={composerHeight}
      composerClearance={composerClearance}
      keyboardRestingLift={keyboardRestingLift}
      keyboardDockedComposerHeight={keyboardDockedComposerHeight}
      followComposerGrowth={followComposerGrowth}
      animateOpening={animateOpening}
      onPreparedLayout={prepared && phoneChatRead.stage && !phoneChatRead.opening
        ? reportPreparedLayout : undefined}
      loaded={showEmpty || (animateOpening
        ? (prepared || selected) && conversation.initialWindowReady
        : sessionLoaded)}
      hasMore={selected ? conversation.conversationHasMore : undefined}
      loadingOlder={selected && conversation.conversationLoadingOlder}
      onLoadOlder={conversation.loadOlderMessages}
      quickReplies={quickReplies}
      tail={tail}
    />
  )
})

const NextChat = memo(function NextChat({
  session,
  sessionId,
  readRows,
  projectRows,
  dockReady,
  onComposerLayout,
  headerTitle,
  headerTreeLabel,
  resolveNextChat,
  ground,
  onBack,
  onBackChat,
  onForwardChat,
  onOpenBoard,
  onOpen,
  onSwitch,
  sidebarWidth,
  siblingSheetRef,
}: {
  session?: SessionRow
  sessionId: string
  readRows: () => readonly SessionRow[]
  projectRows: ReturnType<typeof useTeamMachineBoardRowData>['projectRows']
  dockReady: boolean
  onComposerLayout?: () => void
  headerTitle?: string
  headerTreeLabel?: string
  resolveNextChat: () => NextChatPreview | undefined
  ground: string
  onBack: () => void
  onBackChat: () => void
  onForwardChat: () => void
  onOpenBoard: (target: ChatBoardTarget) => void
  onOpen: (id: string) => void
  onSwitch: (id: string) => void
  // set when the board is a sidebar to the chat's left; the composer then
  // rests at the bottom of the chat column instead of over a sheet.
  sidebarWidth?: number
  // the shared sibling sheet's handle, owned by the page so the sheet can
  // render where it presents: nested in the board sheet on phones, beside
  // the chat where the board is a sidebar.
  siblingSheetRef: RefObject<SiblingSheetHandle | null>
}) {
  const insets = useSafeAreaInsets()
  const window = useWindowSize()
  const dark = useSystemScheme() === 'dark'
  const skinId = useAppSkinId()
  const hardwareSkin = skinId === 'hardware' || skinId === 'chrome'
  const retro = skinId === 'retro'
  const headerHeight = useHeaderHeight()
  const displayCornerRadius = useSafeAreaCornerRadius() || 55
  const isFocused = useIsFocused()
  const { tiltX, tiltY } = useDeviceTiltValues(hardwareSkin && isFocused)
  const dpr = globalThis.devicePixelRatio || 3
  const hasBranch = !!headerTreeLabel
  const capsuleHeight = CAPSULE_CHROME + (hasBranch ? SESSION_TITLE_LINES_HEIGHT.withBranch : SESSION_TITLE_LINES_HEIGHT.withoutBranch)
  // a retro conversation sets its author strip flush under the bar
  const capsuleTop = retro ? Math.max(insets.top, headerHeight ?? 0) : insets.top
  // the lcd grows by the branch line and its gap.
  const lcdBranchRoom = hasBranch ? 16 : 0
  const lcdHeight = insets.top + 54 + lcdBranchRoom
  const lcdLip = 2
  const lcdCanvasHeight = lcdHeight + lcdLip
  const lcdTopRadius = Math.max(12, displayCornerRadius - 4)
  const rollGapHeight = 1.6
  const rollHeight = skinId === 'chrome' ? 30 : 16
  const rollCanvasHeight = lcdHeight + rollGapHeight + rollHeight
  // each chat page owns its composer's host, so a chat pushed over another
  // chat never draws into the one beneath it.
  const composerHost = `chat-composer:${useId()}`
  const commands = useTeamMachineCommands()
  const { openCloseReason } = useFloatingPip()
  const { connection, reconnect } = useTeamMachineConnection()
  const composerOccupiedHeight = useSharedMobileComposerOccupiedHeight()
  const handleAnswer = useCallback(
    (option: { label: string; index: number }) => {
      void commands.answerSession(sessionId, option)
    },
    [commands, sessionId],
  )
  const pendingLaunch = usePendingSessionLaunch(sessionId)
  const starting = !!pendingLaunch && !pendingLaunch.projected
  // beside a sidebar the composer rests just above the home indicator.
  // over the minimized sheet it rests exactly on the sheet's top: the
  // edge-attached detent excludes the bottom safe area, so the top sits
  // detent + inset above the window bottom. there is no bottom stand-off
  // (measured: the glass runs full-width to the window bottom edge).
  // a retro or hardware composer rests on the skin's solid dock.
  const barSkin = barSkinOf(skinId)
  const dockHeight = barSkin ? TAB_ROW_HEIGHT[barSkin] : BOARD_MIN_HEIGHT - (hardwareSkin ? 3 : 0)
  const lift = sidebarWidth === undefined ? dockHeight + insets.bottom : insets.bottom + 10
  useMiniToastBottomOffset(
    (sidebarWidth === undefined ? dockHeight : 10) + composerOccupiedHeight,
    isFocused,
  )

  const onSubmit = useCallback(
    (targetId: string, text: string) => deliverReply(commands, targetId, text),
    [commands],
  )
  // the capsule's menu carries the split chat's session actions: terminal,
  // diff, parents, organize, restart and close.
  const router = useRouter()
  const resolvedHeaderTitle = headerTitle ?? (session ? sessionDisplayTitle(session) : 'Chat')
  const diffFileCount = useTeamMachineSessionDiffFileCount(sessionId)
  const openDiff = useCallback(() => {
    void One.Haptics.selection()
    dismissMobileKeyboard()
    router.push(`/session/${encodeURIComponent(sessionId)}/diff` as Href)
  }, [router, sessionId])
  // fleet ticks rebuild the rows: the menu reads them through refs, and the
  // parents list moves only when its slugs do. keep native session-action
  // menus, workflow catalog queries, and fleet selectors off frame 1 of chat
  // push by sharing the screen's dockReady frame gate instead of chaining
  // bridge layout-effects.
  const menusReady = dockReady
  const directParentId = session?.parent_id?.trim() ?? ''
  const selectParents = useCallback(
    ({ rows }: TeamMachineSessions): ChatParentsSnapshot => {
      if (!directParentId) return EMPTY_PARENTS_SNAPSHOT
      const byId = new Map<string, SessionRow>()
      for (const row of rows) byId.set(row.id, row)
      const next: { id: string; title: string }[] = []
      const seen = new Set([sessionId])
      let current = directParentId
      while (current && !seen.has(current)) {
        seen.add(current)
        const parent = byId.get(current)
        next.push({ id: current, title: parent ? sessionDisplaySlug(parent) : current })
        if (!parent) break
        current = parent.parent_id?.trim() ?? ''
      }
      return {
        parents: next,
        parentOpenable: next.length > 0 && byId.has(next[0]!.id),
      }
    },
    [directParentId, sessionId],
  )
  const parentsSnapshot = useTeamMachineSessionsSelector(
    menusReady && directParentId ? selectParents : selectNoParents,
    sameParentsSnapshot,
    Boolean(isFocused && menusReady && directParentId),
  )
  const parents = directParentId ? parentsSnapshot.parents : EMPTY_PARENTS
  const parentOpenable = directParentId ? parentsSnapshot.parentOpenable : false
  const machineRows = useTeamMachineMachineRowsSelector(
    menusReady ? selectIdentityMachines : selectNoMachines,
    sameBoardMachineRows,
    isFocused && menusReady,
  )
  const knownProjectId = useMemo(
    () =>
      menusReady && session?.project_id && projectRows.some((project) => project.project_id === session.project_id)
        ? session.project_id
        : undefined,
    [menusReady, projectRows, session?.project_id],
  )
  const selfMachineId = useMemo(
    () => machineRows.find((machine) => machine.role === 'self')?.machine_id,
    [machineRows],
  )
  const preferredSurface = useMainSurfacePref(sessionId)
  const terminalAvailable = !!session && !starting && hasTerminal(session) && isWorker(session)
  const terminalOnly = !!session && isTerminalOnly(session)
  const terminalShown = terminalAvailable && (terminalOnly || preferredSurface === 'terminal')
  const [terminalMounted, setTerminalMounted] = useState(false)
  if (terminalShown && !terminalMounted) setTerminalMounted(true)
  const openTerminal = useCallback(() => {
    void One.Haptics.selection()
    if (!terminalShown) markTerminalFlip(sessionId)
    setMainSurfacePref(sessionId, terminalShown ? 'chat' : 'terminal')
  }, [sessionId, terminalShown])
  const canOpenTerminal = terminalAvailable && !terminalOnly
  const openHandoffReplacement = useStableCallback(() => siblingSheetRef.current?.open('handoff', '', sessionId, 'replace'))
  const openHandoffAdditional = useStableCallback(() => siblingSheetRef.current?.open('handoff', '', sessionId, 'additional'))
  const openChildSession = useStableCallback(() => siblingSheetRef.current?.open('child', '', sessionId))
  // handoff and child sessions open in the shared sibling sheet above this chat.
  const moveMachines = machineRows
  const rawSessionActions = useMemo(
    () =>
      menusReady && session
        ? sessionMenuActions({
            session,
            commands,
            openCloseReason,
            relaunchAvailable: !!spawnIntentForSession(session),
            getSessions: readRows,
            getMachines: () => moveMachines,
            handoffSheet: {
              onReplacement: openHandoffReplacement,
              onAdditional: openHandoffAdditional,
            },
            addChildAction: {
              id: 'add-child-session',
              title: 'New Child Session',
              onSelect: openChildSession,
            },
            onAfterRestart: onOpen,
            onAfterClose: onBack,
          })
        : [],
    [commands, menusReady, moveMachines, openChildSession, openCloseReason, openHandoffAdditional, openHandoffReplacement, onBack, onOpen, readRows, session],
  )
  const sessionActions = useStableMenuActions(rawSessionActions, true)
  const titleMenu = useMemo((): SessionMenuContent => ({
    title: resolvedHeaderTitle,
    diffFileCount,
    onOpenDiff: session ? openDiff : undefined,
    parents,
    onSelectParent: onOpen,
    sessionActions: starting ? [] : sessionActions,
    onShowInOverview: onBack,
  }), [diffFileCount, onBack, onOpen, openDiff, parents, resolvedHeaderTitle, session, sessionActions, starting])
  const headerChip = useMemo(
    () => session ? <ChatHeaderMetaChip session={session} title={resolvedHeaderTitle} bare={hardwareSkin} /> : undefined,
    [hardwareSkin, resolvedHeaderTitle, session],
  )
  // a tap on the capsule grows the agent info card out of the capsule's rect,
  // and pulling the capsule down grows it under the finger.
  const capsuleRef = useRef<HTMLDivElement>(null)
  const infoProgress = useValue(0)
  const infoPull = useValue(0)
  const [infoOrigin, setInfoOrigin] = useState<{
    origin: InfoCardOrigin
    bounds: { left: number; width: number; height: number; bottom: number }
    pull?: InfoCardPull
  } | null>(null)
  // the root portal can outlive a covered chat and intercept the next chat's gestures.
  if (!isFocused && infoOrigin) setInfoOrigin(null)
  const showInfo = useStableCallback((pulled: boolean) => {
    const rect = capsuleRef.current?.getBoundingClientRect()
    if (!session || !rect || infoOrigin) return
    void One.Haptics.impact('soft')
    dismissMobileKeyboard()
    infoProgress.set(0)
    // the capsule is centered at the top of the chat column, which starts
    // after the sidebar; the card floats in the window's top layer.
    const left = sidebarWidth ?? 0
    const width = window.width - left
    setInfoOrigin({
      origin: { x: left + (retro ? 0 : (width - rect.width) / 2), y: capsuleTop + (hardwareSkin ? 4 : 0), width: rect.width, height: rect.height },
      bounds: { left, width, height: window.height, bottom: lift },
      pull: pulled ? { drag: infoPull } : undefined,
    })
  })
  const openInfo = useStableCallback(() => showInfo(false))
  const closeInfo = useStableCallback(() => setInfoOrigin(null))
  const capsulePullRef = useGesture(
    useMemo(
      () =>
        Gestures.pan({
          activeOffsetY: [-Infinity, 8],
          failOffsetX: [-12, 12],
          outputs: { translationY: infoPull },
          onStart: ({ translation }) => {
            infoPull.set(translation.y)
            showInfo(true)
          },
          onEnd: ({ translation, velocity }, success) => {
            const release = { translation: translation.y, velocity: success ? velocity.y : 0 }
            setInfoOrigin((shown) => (shown?.pull && !shown.pull.release ? { ...shown, pull: { ...shown.pull, release } } : shown))
          },
        }),
      [infoPull, showInfo],
    ),
  )
  const capsuleNode = useCallback((node: HTMLDivElement | null) => {
    capsuleRef.current = node
    return capsulePullRef(node)
  }, [capsulePullRef])
  const capsuleMotion = useMemo(() => {
    const { clamp, multiply, subtract } = Values
    return { opacity: subtract(1, clamp(multiply(infoProgress, 4), 0, 1)) }
  }, [infoProgress])
  const { workflowMenu, handleWorkflowSelect } = useOverviewWorkflowRun({
    connectionStatus: connection.status,
    projectId: knownProjectId,
    selfMachineId,
    session: menusReady ? session : undefined,
  })
  // the split composer's corner controls and more menu.
  const cornerControls = useMemo(
    () => canOpenTerminal ? (
      <div {...cornerControlsRow}>
        <div
          {...(terminalShown ? composerCornerButtonOn : composerCornerButton)}
          data-testid="next-chat-terminal"
          onClick={openTerminal}
          role="button"
          aria-label={terminalShown ? 'Show chat' : 'Show terminal'}
          style={retro ? {
            width: RETRO_CONTROL_SIZE,
            height: RETRO_CONTROL_SIZE,
            backgroundColor: terminalShown ? '#344658' : 'transparent',
            borderRadius: 4,
          } : undefined}
        >
          <Terminal size={18} color={retro ? RETRO_BAR_TEXT : terminalShown ? 'color1' : 'color12'} />
        </div>
      </div>
    ) : null,
    [canOpenTerminal, openTerminal, retro, terminalShown],
  )
  const moreMenu = useMemo(
    () => (
      <OverviewMoreMenu
        color={retro ? RETRO_BAR_TEXT : undefined}
        size={retro ? RETRO_CONTROL_SIZE : undefined}
        variant="chat"
        sessionActions={sessionActions}
        onRefresh={reconnect}
        reconnectMenuTitle={connection.status === 'live' ? 'Refresh' : 'Reconnect'}
        reconnectMenuSubtitle={connection.status === 'live' ? 'Reload sessions' : 'Try connecting again'}
      />
    ),
    [connection.status, reconnect, resolvedHeaderTitle, retro, sessionActions],
  )
  // the overview's own composer, floating over the chat on its glass card
  // instead of the overview's band. back is also the stack's edge swipe, and
  // the board is the sheet under it.
  const taskRowsRef = useRef<readonly TaskAssignmentRow[]>(EMPTY_TASK_ROWS)
  const updateTaskRows = useCallback((rows: readonly TaskAssignmentRow[]) => {
    taskRowsRef.current = rows
  }, [])
  const handleSendMenuSelect = useStableCallback((id: string, targetId: string, text: string) => {
    if (id !== ADD_TASK_ID || !text.trim()) return
    const title = addQueuedTask({
      tasks: taskRowsRef.current,
      sessionId: targetId,
      project: session?.project_id ?? undefined,
      text,
    })
    void commands.sendToSession(targetId, `Added to your task queue: "${title}" (\`tm task list --assignee ${targetId}\`)`, { hold: { until: 'next_wake' } })
    dismissMobileKeyboard()
    onOpenBoard('tasks')
  })
  const composerSurface = useMemo(
    () => ({
      // only the focused chat on top of the stack drives the live composer;
      // chats under it keep theirs at rest.
      active: isFocused,
      priority: 1,
      session,
      sessionId,
      connected: connection.status === 'live',
      connectionStatus: connection.status,
      idleSingleLine: true,
      appearance: 'glass' as const,
      modelControl: true,
      suggestedReplies: session?.latest_summary_suggested_replies ?? undefined,
      maxInputLines: 4,
      // the composer rests above the minimized board, or spans the chat
      // column beside the sidebar.
      restingLift: lift,
      sideInset: COMPOSER_SIDE_INSET,
      host: composerHost,
      onRestingLayout: onComposerLayout,
      floatingTargetContent: cornerControls,
      sendLeadingContent: moreMenu,
      workflowMenu,
      onWorkflowSelect: handleWorkflowSelect,
      onSubmit,
      sendMenu: ADD_TASK_MENU,
      onSendMenuSelect: handleSendMenuSelect,
      // dragging the composer right goes back a chat, as the split view's
      // composer did; the draft stays with the chat it was typed in.
      onSwipeBack: onBackChat,
      onSwipeForward: onForwardChat,
      swipeBackWithContent: true,
    }),
    [composerHost, connection.status, cornerControls, handleSendMenuSelect, handleWorkflowSelect, isFocused, lift, moreMenu, onBackChat, onComposerLayout, onForwardChat, onSubmit, session, sessionId, workflowMenu],
  )
  useSharedMobileComposerSurface(composerHost, composerSurface)

  // a closed chat offers its parent when the list can open it.
  const parentId = parents[0]?.id
  const resumeView = useRef<object | undefined>(undefined)
  useLayoutEffect(() => {
    resumeView.current = isFocused ? {} : undefined
    return () => { resumeView.current = undefined }
  }, [isFocused, sessionId])
  const resumeSession = useStableCallback(async () => {
    const view = resumeView.current
    if (!view || !session) return
    await resumeSessionWithFeedback(commands, session, (id) => {
      if (id !== sessionId && resumeView.current === view) onOpen(id)
    })
  })
  const exited = session?.exited_at_ms != null && !starting
  const request = session && pendingChatRequest(session)
  const closedTail = useMemo(
    () => exited ? (
      <ClosedSessionTail
        onResume={resumeSession}
        onOpenParent={parentId && parentOpenable ? () => onOpen(parentId) : undefined}
      />
    ) : undefined,
    [exited, onOpen, parentId, parentOpenable, resumeSession],
  )
  const feedTail = useChatNoticesTail(session, closedTail)
  useEffect(() => {
    settleAttention(sessionId)
  }, [sessionId])
  // the stack keeps chats mounted behind the board, so only the focused one reads its replies
  useEffect(() => {
    if (isFocused && session) markSessionViewed(session.id, nowMs())
  }, [isFocused, session])

  // right-edge pull swaps in place to the next chat in main-list order without
  // pushing onto the native stack, leaving left-edge back untouched.
  const edgePullX = useValue(0)
  const edgePullTranslationX = useValue(0)
  const [edgePeek, setEdgePeek] = useState<{ active: boolean; nextChat: NextChatPreview | undefined }>({
    active: false,
    nextChat: undefined,
  })
  const edgePeeking = edgePeek.active
  const nextChat = edgePeek.nextChat
  const peekedNextChatRef = useRef<NextChatPreview | undefined>(undefined)
  const [edgeReady, setEdgeReady] = useState(false)
  const hidePeekTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const hasNextChat = edgePeeking ? !!nextChat : true
  const chatSurfaceWidth = sidebarWidth === undefined ? window.width : Math.max(320, window.width - sidebarWidth)

  const clearHidePeekTimer = useStableCallback(() => {
    if (hidePeekTimerRef.current) {
      clearTimeout(hidePeekTimerRef.current)
      hidePeekTimerRef.current = null
    }
  })
  useEffect(() => clearHidePeekTimer, [clearHidePeekTimer])

  const readEdgeBounds = useStableCallback(() => ({
    windowWidth: window.width,
    surfaceWidth: chatSurfaceWidth,
    topSafeY: insets.top + capsuleHeight + 8,
    bottomSafeY: window.height - Math.max(lift + composerOccupiedHeight, lift + 72),
    nextId: peekedNextChatRef.current?.sessionId,
  }))
  const beginEdgePeek = useStableCallback(() => {
    clearHidePeekTimer()
    const resolved = resolveNextChat()
    peekedNextChatRef.current = resolved
    setEdgePeek({ active: true, nextChat: resolved })
    setEdgeReady(false)
    void One.Haptics.impact('soft')
  })
  const updateEdgeReady = useStableCallback((ready: boolean) => {
    setEdgeReady((previous) => {
      if (previous !== ready && ready) void One.Haptics.selection()
      return ready
    })
  })
  const commitNextChat = useStableCallback((targetId: string, width: number) => {
    clearHidePeekTimer()
    dismissMobileKeyboard()
    peekedNextChatRef.current = undefined
    setEdgePeek({ active: false, nextChat: undefined })
    setEdgeReady(false)
    onSwitch(targetId)
    edgePullX.set(Math.min(72, Math.round(width * 0.18)))
    void edgePullX.setSource(ease(0, 210))
  })
  const cancelEdgePeek = useStableCallback(() => {
    void edgePullX.setSource(ease(0, 200))
    setEdgeReady(false)
    clearHidePeekTimer()
    hidePeekTimerRef.current = setTimeout(() => {
      hidePeekTimerRef.current = null
      peekedNextChatRef.current = undefined
      setEdgePeek({ active: false, nextChat: undefined })
    }, 210)
  })

  const rightEdgeGesture = useMemo(
    () =>
      createRightEdgeGesture({
        edgePullTranslationX,
        edgePullX,
        readEdgeBounds,
        beginEdgePeek,
        updateEdgeReady,
        commitNextChat,
        cancelEdgePeek,
      }),
    [beginEdgePeek, cancelEdgePeek, commitNextChat, edgePullTranslationX, edgePullX, readEdgeBounds, updateEdgeReady]
  )

  const rightEdgeRef = useGesture(rightEdgeGesture)
  const chatMotion = useMemo(() => {
    const { add, max, min, multiply } = Values
    return {
      x: add(multiply(min(0, edgePullX), hasNextChat ? 0.32 : 0.14), max(0, edgePullX)),
    }
  }, [edgePullX, hasNextChat])
  const peekMotion = useMemo(() => {
    const { add, min } = Values
    return {
      x: add(chatSurfaceWidth, min(0, edgePullX)),
    }
  }, [chatSurfaceWidth, edgePullX])

  return (
    <div ref={rightEdgeRef} {...page} data-testid={`focused-chat:${sessionId}`} style={{ position: 'relative', backgroundColor: ground, overflow: 'hidden' }}>
      {hardwareSkin ? <Skinned skin="app.ground" state={{ dark }} style={overlayAbsoluteFill} /> : null}
      <div {...page} motion={chatMotion} style={{ position: 'relative', zIndex: 1, backgroundColor: hardwareSkin ? 'transparent' : ground }}>
      <Activity mode={terminalShown ? 'hidden' : 'visible'}>
      <ConnectedSessionFeed
        active={isFocused && !terminalShown}
        onOpenBoard={onOpenBoard}
        key={sessionId}
        sessionId={sessionId}
        groundColor={hardwareSkin ? 'transparent' : ground}
        awaiting={!!session?.awaiting_answer && !request}
        showEmpty={!session}
        sessionLive={!!session && isLive(session) && session.state !== SESSION_STOPPING}
        sessionWorking={!!session && sessionStatus(session) === 'working'}
        onAnswer={handleAnswer}
        topInset={hardwareSkin ? 80 + lcdBranchRoom : capsuleHeight + capsuleTop - insets.top}
        // the feed's tail clears the composer and the board under it. the
        // occupied height already holds every line the composer grows by, so
        // it is the whole reserve: the feed's occupied extra would count
        // growth past its 118pt baseline a second time. the keyboard docks
        // the composer without the lift.
        composerHeight={composerOccupiedHeight + lift}
        composerClearance={0}
        keyboardRestingLift={lift}
        keyboardDockedComposerHeight={composerOccupiedHeight + lift}
        // the occupied height in the reserve already follows the composer's
        // growth; translating by it too lifted the tail twice as far.
        followComposerGrowth={false}
        quickReplies={session?.latest_summary_suggested_replies ?? undefined}
        tail={feedTail}
        request={request}
      />
      </Activity>
      {/* the terminal mounts on its first flip and stays mounted, so flipping
          back and forth keeps its scrollback and connection. it ends where the
          composer begins. */}
      {terminalMounted && session ? (
        <Activity mode={terminalShown ? 'visible' : 'hidden'}>
          <FocusedChatTerminal
            top={capsuleTop + capsuleHeight}
            restingLift={lift}
            composerOccupiedHeight={composerOccupiedHeight}
            sessionId={sessionId}
            machineId={session.machine_id}
            baseUrl={connection.url}
            token={connection.token}
            connected={connection.status === 'live'}
            active={isFocused && terminalShown}
            canInput={connection.status === 'live' && terminalAvailable}
          />
        </Activity>
      ) : null}
      <PortalHost name={composerHost} style={overlayAbsoluteFill} />
      {menusReady ? <TaskRowsBridge onRows={updateTaskRows} /> : null}
      {hardwareSkin ? (
        <>
          {skinId === 'hardware' ? <Stack.Screen options={{ statusBarStyle: 'light' }} /> : null}
          <Skinned
            skin="chat.rolloff"
            state={{
              dark: dark ? 1 : 0,
              dpr,
              edgeGap: 4,
              topRadius: lcdTopRadius,
              bottomRadius: 9,
              gapHeight: rollGapHeight,
              rollHeight,
              lcdHeight,
            }}
            style={{
              position: 'absolute',
              top: 0,
              left: 0,
              right: 0,
              height: rollCanvasHeight,
              zIndex: 2,
              pointerEvents: 'none',
            }}
          />
          <Skinned
            skin="chat.lcd.top"
            state={{
              dark: dark ? 1 : 0,
              dpr,
              edgeGap: 4,
              topRadius: lcdTopRadius,
              bottomRadius: 9,
              lipBelow: lcdLip,
              glowY: insets.top + 18,
            }}
            style={{
              position: 'absolute',
              top: 0,
              left: 0,
              right: 0,
              height: lcdCanvasHeight,
              zIndex: 3,
              pointerEvents: 'none',
            }}
          />
          <div
            style={{
              position: 'absolute',
              top: insets.top + 4,
              left: 16,
              right: 16,
              zIndex: 4,
              display: 'flex',
              flexDirection: 'column',
              alignItems: 'center',
              pointerEvents: 'none',
              colorScheme: 'dark',
              '--color10': '#a9abaf',
              '--color11': '#d8d6d0',
              '--color12': '#f1efe9',
            }}
          >
            <div ref={capsuleNode} className="tm-pip-pass" style={{ pointerEvents: 'auto' }} motion={capsuleMotion}>
              <SessionTitleMenu
                menu={titleMenu}
                branchLabel={headerTreeLabel ?? ''}
                launchId={sessionId}
                chip={headerChip}
                onOpenInfo={session ? openInfo : undefined}
              />
            </div>
          </div>
          <Skinned
            skin="chat.lcd.cover"
            state={{
              dark: dark ? 1 : 0,
              dpr,
              tiltX,
              tiltY,
              edgeGap: 4,
              topRadius: lcdTopRadius,
              bottomRadius: 9,
              lipBelow: lcdLip,
            }}
            style={{
              position: 'absolute',
              top: 0,
              left: 0,
              right: 0,
              height: lcdCanvasHeight,
              zIndex: 5,
              pointerEvents: 'none',
            }}
          />
        </>
      ) : (
        /* the chat's centered header capsule; the cap keeps a long slug or
           branch from spanning the screen. */
        <div {...capsule} style={retro ? { top: capsuleTop, left: 0, right: 0, alignItems: 'stretch' } : { top: capsuleTop }}>
          <div ref={capsuleNode} {...capsuleShell} className="tm-pip-pass" style={{ pointerEvents: 'auto' }} motion={capsuleMotion}>
          <ChatHeaderGlass radius={CAPSULE_RADIUS} centered>
            <SessionTitleMenu
              menu={titleMenu}
              branchLabel={headerTreeLabel ?? ''}
              launchId={sessionId}
              chip={headerChip}
              onOpenInfo={session ? openInfo : undefined}
            />
          </ChatHeaderGlass>
          </div>
        </div>
      )}
      {session && infoOrigin ? (
        <ChatAgentInfoPortal
          origin={infoOrigin.origin}
          bounds={infoOrigin.bounds}
          progress={infoProgress}
          pull={infoOrigin.pull}
          session={session}
          branchLabel={headerTreeLabel ?? ''}
          chip={headerChip}
          menu={titleMenu}
          diffFileCount={diffFileCount}
          onOpenDiff={openDiff}
          onOpenSession={onOpen}
          onDismissed={closeInfo}
        />
      ) : null}
      </div>
      {edgePeeking ? (
        nextChat ? (
          <div
            {...nextChatPeekCard}
            data-testid="next-chat-edge-peek"
            motion={peekMotion}
            style={{ backgroundColor: ground, paddingTop: insets.top + 20, paddingBottom: lift + 36 }}
          >
            <div {...nextChatPeekBadge} style={edgeReady ? { backgroundColor: systemColor.systemBlue } : undefined}>
              <span {...nextChatPeekEyebrow} style={edgeReady ? { color: '#ffffff' } : undefined}>
                {edgeReady ? 'Release for next chat' : 'Next chat'}
              </span>
            </div>
            <span {...nextChatPeekTitle}>{nextChat.title}</span>
            {nextChat.subtitle ? <span {...nextChatPeekSubtitle}>{nextChat.subtitle}</span> : null}
            {nextChat.summary ? <span {...nextChatPeekSummary}>{nextChat.summary}</span> : null}
          </div>
        ) : (
          <div {...endOfListPill} data-testid="next-chat-edge-end" style={{ top: Math.round(window.height * 0.44) }}>
            <span {...nextChatPeekEyebrow}>End of list</span>
          </div>
        )
      ) : null}
    </div>
  )
})

const NO_CARDS: OverviewCard[] = []
const EMPTY_TASK_ROWS: readonly TaskAssignmentRow[] = []
const ADD_TASK_ID = 'add-task'
const ADD_TASK_MENU = {
  items: [{ id: ADD_TASK_ID, title: 'Add Task', subtitle: 'Queue it for this agent', payload: 'required' as const }],
}

// the chat reads the fleet's task rows only when a task is added, so their
// updates never re-render the chat itself.
function TaskRowsBridge({ onRows }: { onRows: (rows: readonly TaskAssignmentRow[]) => void }) {
  const { rows } = useTaskAssignments()
  useLayoutEffect(() => {
    onRows(rows)
  }, [onRows, rows])
  return null
}

// the overview's live cards, built by the same pipeline the overview board uses.
// inactive skips the build and keeps the last stabilized cards: a pushed chat's
// first paint needs no cards, and an unfocused shell underneath keeps its painted
// chrome without rebuilding every card on background ticks.
export function useNextBoardCards(active = true): OverviewCard[] {
  const sessions = useTeamMachineSessions()
  const overviewRows = useTeamMachineBoardRowData()
  const tasks = useTaskAssignments()
  const sortMode = useOverviewSort()
  const cursorsHydrated = useSessionViewCursorsHydrated()
  const viewedAtBySession = useMemo(
    () => readSessionViewCursors(),
    // per-row unread state subscribes in OverviewGrid's BoardRow so markSessionViewed never rebuilds the list.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [cursorsHydrated, sessions.liveRows],
  )
  const presentations = useOverviewAgentPresentations(useMachineConfigCatalogGlobals().rows)
  const built = useMemo(
    () =>
      active
        ? buildOverview(
        sessions.liveRows.filter((row) => row.state !== SESSION_STOPPING),
        overviewRows.projectRows,
        overviewRows.worktreeRows,
        overviewRows.machineRows,
        sortMode,
        tasks.rows,
        viewedAtBySession,
        'live',
        presentations,
      )
        : null,
    [
      active,
      overviewRows.machineRows,
      overviewRows.projectRows,
      overviewRows.worktreeRows,
      presentations,
      sessions.liveRows,
      sortMode,
      tasks.rows,
      viewedAtBySession,
    ],
  )
  return useBoardCards(built)
}

type NextBoardHostProps = {
  openId: string
  onOpen: (id: string) => void
  view: BoardView
  feedFilter: FeedFilter
  onFeedFilter: (filter: FeedFilter) => void
  onFeedOpened?: () => void
  minimized: boolean
  sidebar?: boolean
  familyVisit?: number
  onSelectView: (view: BoardView) => void
  onShowChat: () => void
  siblingSheetRef: RefObject<SiblingSheetHandle | null>
}

// keeps useSpawnMenuItems and SiblingSheetHost out of chat open until the user
// actually invokes New Chat, Handoff, or New Child from the chat menu or board.
const LazySiblingSheetHost = forwardRef<SiblingSheetHandle, { defaultSourceSessionId: string }>(
  function LazySiblingSheetHost({ defaultSourceSessionId }, ref) {
    const innerRef = useRef<SiblingSheetHandle>(null)
    const pendingOpenRef = useRef<Parameters<SiblingSheetHandle['open']> | null>(null)
    const [mounted, setMounted] = useState(false)
    useImperativeHandle(ref, () => ({
      open: (...args) => {
        if (innerRef.current) {
          innerRef.current.open(...args)
          return
        }
        pendingOpenRef.current = args
        setMounted(true)
      },
    }), [])
    if (!mounted) return null
    return (
      <MountedSiblingSheet
        innerRef={innerRef}
        pendingOpenRef={pendingOpenRef}
        defaultSourceSessionId={defaultSourceSessionId}
      />
    )
  },
)

function MountedSiblingSheet({
  innerRef,
  pendingOpenRef,
  defaultSourceSessionId,
}: {
  innerRef: RefObject<SiblingSheetHandle | null>
  pendingOpenRef: RefObject<Parameters<SiblingSheetHandle['open']> | null>
  defaultSourceSessionId: string
}) {
  const { spawnTargets, newChatMenuItems } = useSpawnMenuItems()
  useLayoutEffect(() => {
    const pending = pendingOpenRef.current
    if (!pending || !innerRef.current) return
    pendingOpenRef.current = null
    innerRef.current.open(...pending)
  })
  return (
    <SiblingSheetHost
      ref={innerRef}
      defaultSourceSessionId={defaultSourceSessionId}
      menuItems={newChatMenuItems}
      targets={spawnTargets}
      onOpenLaunched={openLaunchedChat}
    />
  )
}

const NextBoardHost = memo(function NextBoardHost(props: NextBoardHostProps) {
  const [activated, setActivated] = useState(Boolean(props.sidebar || !props.minimized))
  if ((props.sidebar || !props.minimized) && !activated) setActivated(true)
  if (!activated) {
    return (
      <NextBoardMinimized
        openId={props.openId}
        view={props.view}
        onOpen={props.onOpen}
        onSelectView={props.onSelectView}
        onShowChat={props.onShowChat}
      />
    )
  }
  return <NextBoardExpanded {...props} />
})

function sameDockEntries(a: DockEntry[], b: DockEntry[]): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  return a.every((entry, index) => {
    const other = b[index]!
    return (
      entry.key === other.key &&
      entry.label === other.label &&
      entry.symbol === other.symbol &&
      entry.selectedSymbol === other.selectedSymbol &&
      ('view' in entry ? ('view' in other && entry.view === other.view) : ('sessionId' in other && entry.sessionId === other.sessionId))
    )
  })
}

function buildDockEntries(
  catalogRows: ReturnType<typeof useMachineConfigCatalogGlobals>['rows'],
  liveIds: ReadonlySet<string>,
): DockEntry[] {
  const configured = catalogRows.find((row) => row.agent_catalog.dock?.length)?.agent_catalog.dock ?? BUILT_IN_DOCK
  const agents = catalogRows.flatMap((row) => row.agent_catalog.agents)
  return configured.flatMap((item): DockEntry[] => {
    if (item.view) {
      if (!(item.view in DOCK_VIEWS)) return []
      const view = item.view as BoardView
      const meta = DOCK_VIEWS[view]!
      return [{
        key: view,
        view,
        label: meta.label,
        symbol: item.symbol || meta.symbol,
        selectedSymbol: item.symbol ? undefined : meta.selectedSymbol,
      }]
    }
    const match = agents
      .filter((candidate) => candidate.id === item.profile || candidate.name === item.profile)
      .map((agent) => ({ agent, sessionId: agent.runtime.session_ids.find((id) => liveIds.has(id)) }))
      .find((entry) => entry.sessionId)
    if (!match?.sessionId) return []
    const { agent, sessionId } = match
    return [{
      key: agent.id,
      sessionId,
      label: agent.presentation.label,
      symbol: item.symbol || AGENT_SYMBOL,
      selectedSymbol: item.symbol ? undefined : AGENT_SELECTED_SYMBOL,
    }]
  })
}

function useLiveDock(): DockEntry[] {
  const catalogRows = useMachineConfigCatalogGlobals().rows
  const selectDock = useCallback(
    ({ liveRows }: TeamMachineSessions) => {
      const liveIds = new Set<string>()
      for (const row of liveRows) {
        if (row.state !== SESSION_STOPPING) liveIds.add(row.id)
      }
      return buildDockEntries(catalogRows, liveIds)
    },
    [catalogRows],
  )
  return useTeamMachineSessionsSelector(selectDock, sameDockEntries)
}

function NextBoardMinimized({
  openId,
  view,
  onOpen,
  onSelectView,
  onShowChat,
  flush,
}: Pick<NextBoardHostProps, 'openId' | 'view' | 'onOpen' | 'onSelectView' | 'onShowChat'> & { flush?: boolean }) {
  const dock = useLiveDock()
  const codeCount = useTeamMachineSessionCommitCount(openId)
  return (
    <div {...(flush ? undefined : coverPage)} data-testid="next-board">
      <BoardDock
        style={flush ? { marginTop: 0, marginBottom: 0 } : SHEET_BAR}
        dock={dock}
        codeCount={codeCount}
        openId={openId}
        view={view}
        minimized
        onOpen={onOpen}
        onSelectView={onSelectView}
        onShowChat={onShowChat}
      />
    </div>
  )
}

type NextBoardActiveSnapshot = {
  cards: OverviewCard[]
  spawnTargets: ReturnType<typeof useSpawnMenuItems>['spawnTargets']
}
const EMPTY_SPAWN_TARGETS: ReturnType<typeof useSpawnMenuItems>['spawnTargets'] = []
const INITIAL_NEXT_BOARD_SNAPSHOT: NextBoardActiveSnapshot = {
  cards: NO_CARDS,
  spawnTargets: EMPTY_SPAWN_TARGETS,
}
const EMPTY_OVERVIEW_MACHINES: OverviewMachine[] = []

// unmount board-card and spawn-target subscriptions while the sheet is minimized
// so live fleet/activity/task/project ticks do not wake the hidden board behind a chat.
const NextBoardActiveBridge = memo(function NextBoardActiveBridge({
  onSnapshot,
}: {
  onSnapshot: (snapshot: NextBoardActiveSnapshot) => void
}) {
  const cards = useNextBoardCards(true)
  const { spawnTargets } = useSpawnMenuItems()
  useLayoutEffect(() => {
    onSnapshot({ cards, spawnTargets })
  }, [cards, onSnapshot, spawnTargets])
  return null
})

const NextBoardDashboardBridge = memo(function NextBoardDashboardBridge({
  cards,
  onMachines,
}: {
  cards: OverviewCard[]
  onMachines: (machines: OverviewMachine[]) => void
}) {
  const machineRows = useTeamMachineMachineRows()
  const machines = useMemo(() => overviewMachines(cards, machineRows), [cards, machineRows])
  useLayoutEffect(() => {
    onMachines(machines)
  }, [machines, onMachines])
  return null
})

const NextBoardDashboardPane = memo(function NextBoardDashboardPane({
  active,
  cards,
  sessionId,
}: {
  active: boolean
  cards: OverviewCard[]
  sessionId: string
}) {
  const [machines, setMachines] = useState<OverviewMachine[]>(EMPTY_OVERVIEW_MACHINES)
  return (
    <>
      <NextBoardDashboardBridge cards={cards} onMachines={setMachines} />
      <Dashboard active={active} warm={true} machines={machines} sessionId={sessionId} />
    </>
  )
})

const NextBoardDockBar = memo(function NextBoardDockBar({
  openId,
  view,
  minimized,
  onOpen,
  onSelectView,
  onShowChat,
}: {
  openId: string
  view: BoardView
  minimized: boolean
  onOpen: (id: string) => void
  onSelectView: (view: BoardView) => void
  onShowChat: () => void
}) {
  const dock = useLiveDock()
  const codeCount = useTeamMachineSessionCommitCount(openId)
  return (
    <BoardDock
      style={SHEET_BAR}
      dock={dock}
      codeCount={codeCount}
      openId={openId}
      view={view}
      minimized={minimized}
      onOpen={onOpen}
      onSelectView={onSelectView}
      onShowChat={onShowChat}
    />
  )
})

function NextBoardExpanded({
  openId,
  onOpen,
  view,
  feedFilter,
  onFeedFilter,
  onFeedOpened,
  minimized,
  sidebar = false,
  familyVisit = 0,
  onSelectView,
  onShowChat,
  siblingSheetRef,
}: NextBoardHostProps) {
  const active = sidebar || !minimized
  const [boardSnapshot, setBoardSnapshot] = useState<NextBoardActiveSnapshot>(INITIAL_NEXT_BOARD_SNAPSHOT)
  const onBoardSnapshot = useCallback((next: NextBoardActiveSnapshot) => {
    setBoardSnapshot((prev) =>
      prev.cards === next.cards && prev.spawnTargets === next.spawnTargets ? prev : next,
    )
  }, [])
  const { cards, spawnTargets } = boardSnapshot
  const emptyProjects = useMemo(() => emptyBoardProjects(spawnTargets), [spawnTargets])
  const launchableWorkspaceKeys = useMemo(
    () => new Set(spawnTargets.filter((target) => target.treeId).map((target) => target.groupKey)),
    [spawnTargets],
  )
  const openNewChatInWorkspace = useCallback((workspaceGroupKey: string) => {
    const target = spawnTargets.find((candidate) => candidate.groupKey === workspaceGroupKey)
    if (target?.treeId) siblingSheetRef.current?.open('new-chat', '', undefined, 'replace', target)
  }, [siblingSheetRef, spawnTargets])
  return (
    <AgentPauseProvider cards={active ? cards : NO_CARDS}>
      {active ? <NextBoardActiveBridge onSnapshot={onBoardSnapshot} /> : null}
      <NextBoard
        cards={cards}
        openId={openId}
        onOpen={onOpen}
        view={view}
        feedFilter={feedFilter}
        onFeedFilter={onFeedFilter}
        onFeedOpened={onFeedOpened}
        minimized={minimized}
        sidebar={sidebar}
        familyVisit={familyVisit}
        onSelectView={onSelectView}
        onShowChat={onShowChat}
        emptyProjects={emptyProjects}
        launchableWorkspaceKeys={launchableWorkspaceKeys}
        onNewChatInWorkspace={openNewChatInWorkspace}
      />
    </AgentPauseProvider>
  )
}

const NextBoard = memo(function NextBoard({
  cards,
  openId,
  onOpen,
  view,
  feedFilter,
  onFeedFilter,
  onFeedOpened,
  minimized,
  sidebar = false,
  familyVisit = 0,
  onSelectView,
  onShowChat,
  emptyProjects,
  launchableWorkspaceKeys,
  onNewChatInWorkspace,
}: {
  cards: OverviewCard[]
  openId: string
  onOpen: (id: string) => void
  view: BoardView
  feedFilter: FeedFilter
  onFeedFilter: (filter: FeedFilter) => void
  onFeedOpened?: () => void
  minimized: boolean
  sidebar?: boolean
  familyVisit?: number
  onSelectView: (view: BoardView) => void
  onShowChat: () => void
  emptyProjects?: readonly OverviewEmptyProject[]
  launchableWorkspaceKeys?: ReadonlySet<string>
  onNewChatInWorkspace?: (workspaceGroupKey: string) => void
}) {
  // the sheet sizes its content to the current detent, so the board fills the
  // visible sheet and each view scrolls to its own end at every detent. a fixed
  // large-detent height hid the bottom of every list at medium.
  const boardVisible = !minimized || sidebar
  // the resting sheet shows only the dock, so a view mounts the first time the
  // board is raised on it and then stays mounted across views and chats: another
  // view's tree is kept under a hidden activity, and a chat switch only passes
  // the new chat down.
  const plate = useAppSkinId() === 'hardware' && !sidebar
  const dark = useSystemScheme() === 'dark'
  const [mounted, setMounted] = useState<readonly BoardView[]>([])
  if (boardVisible && !mounted.includes(view)) setMounted([...mounted, view])
  // the dock marks the new chat with the tap; the views follow in a render behind it.
  const paneId = useDeferredValue(openId)
  const sessionCards = useMemo(() => (familyVisit ? familyCards(cards, paneId) : cards), [cards, familyVisit, paneId])
  const centerRequest = useMemo(() => (familyVisit ? { sessionId: paneId, token: familyVisit } : undefined), [familyVisit, paneId])
  const panes: Record<BoardView, ReactNode> = {
    // each view opens on what belongs to the open chat: its tasks, its machine
    // and account, its commits. the session list leaves the machines out, since
    // the dashboard holds them.
    sessions: <BoardSessions active={boardVisible && view === 'sessions'} cards={sessionCards} centerRequest={centerRequest} openId={paneId} onOpen={onOpen} emptyProjects={familyVisit ? undefined : emptyProjects} launchableWorkspaceKeys={launchableWorkspaceKeys} onNewChatInWorkspace={onNewChatInWorkspace} />,
    feed: <FeedList active={boardVisible && view === 'feed'} warm={true} sessionId={paneId} filter={feedFilter} onFilter={onFeedFilter} onOpenChat={onOpen} onOpened={onFeedOpened} />,
    machines: <NextBoardDashboardPane active={boardVisible && view === 'machines'} cards={cards} sessionId={paneId} />,
    tasks: <BoardTasks active={boardVisible && view === 'tasks'} warm={true} sessionId={paneId} />,
    code: <CodeView active={boardVisible && view === 'code'} warm={true} sessionId={paneId} />,
    activity: <BoardActivity active={boardVisible && view === 'activity'} sessionId={paneId} />,
    attachments: <BoardAttachments sessionId={paneId} />,
    settings: <BoardSettings sessionId={paneId} />,
  }
  const dockBar = (
    <NextBoardDockBar
      openId={openId}
      view={view}
      minimized={minimized}
      onOpen={onOpen}
      onSelectView={onSelectView}
      onShowChat={onShowChat}
    />
  )
  return (
    // no fill of its own: the sheet's native glass is the board's ground. the hardware
    // console's raised board is its metal plate under the plastic strip of keys it rose from.
    <div {...(sidebar ? page : coverPage)} data-testid="next-board">
      {plate ? <Skinned skin="app.ground" state={{ dark }} style={overlayAbsoluteFill} /> : null}
      {plate ? <Skinned skin="hardware.tabs" {...raisedStrip}>{dockBar}</Skinned> : dockBar}
      <div {...boardView} style={plate ? RAISED_CONTENT : undefined}>
        {mounted.map((key) => (
          <Activity key={key} mode={(!minimized || sidebar) && key === view ? 'visible' : 'hidden'}>
            {panes[key]}
          </Activity>
        ))}
      </div>
    </div>
  )
})

// the configured dock resolved against the live board: an agent entry takes
// its agent's live session among the cards, and leaves the dock while none
// runs; an unknown view or agent is skipped. the shell's tab view docks the
// agent entries too.
export function useDock(cards: readonly ({ sessionId: string } | { id: string })[]): DockEntry[] {
  const catalogRows = useMachineConfigCatalogGlobals().rows
  return useStableValue(
    useMemo(() => {
      const live = new Set(cards.map((card) => ('sessionId' in card ? card.sessionId : card.id)))
      return buildDockEntries(catalogRows, live)
    }, [cards, catalogRows]),
  )
}

const BoardDock = memo(function BoardDock({
  dock,
  codeCount,
  openId,
  view,
  minimized,
  onOpen,
  onSelectView,
  onShowChat,
  style,
}: {
  dock: DockEntry[]
  codeCount?: number
  openId: string
  view: BoardView
  minimized: boolean
  onOpen: (id: string) => void
  onSelectView: (view: BoardView) => void
  onShowChat: () => void
  style?: { marginTop: number; marginBottom: number }
}) {
  // past one row's worth the dock pages sideways, a page of icons per swipe,
  // so the bar keeps the tab bar's spacing however many views it holds.
  const [width, setWidth] = useState(0)
  const [host, setHost] = useState<HTMLDivElement | null>(null)
  const onDockLayout = useContext(StartupDockLayout)
  const dockLayoutRef = useSize((width, height) => {
    if (width && height) onDockLayout?.()
  })
  // the minimized and raised sheets each mount their own dock, so the raised
  // one opens on the page holding the chosen icon.
  const scroll = useRef<ScrollHandle>(null)
  const chosen = dock.findIndex((entry) => ('sessionId' in entry ? minimized && entry.sessionId === openId : !minimized && entry.view === view))
  const chosenPage = chosen < 0 ? 0 : Math.floor(chosen / DOCK_PAGE)
  useLayoutEffect(() => {
    if (width && chosenPage) scroll.current?.scrollTo({ x: width * chosenPage, y: 0, animated: false })
  }, [chosenPage, width])
  useLayoutEffect(() => {
    if (!host) return
    const observer = new ResizeObserver(([entry]) => setWidth(Math.floor(entry!.contentRect.width)))
    observer.observe(host)
    return () => observer.disconnect()
  }, [host])
  const skinId = useAppSkinId()
  // retro keys the resting dock only; the hardware console keeps its keys raised too,
  // latching the chosen view
  const barSkin = minimized || skinId === 'hardware' ? barSkinOf(skinId) : undefined
  const buttons = dock.map((entry) => {
        if ('sessionId' in entry) {
          const open = entry.sessionId === openId
          if (barSkin) {
            return (
              <ShellTabButton
                skin={barSkin}
                key={entry.key}
                label={entry.label}
                symbol={entry.symbol as SFSymbolName}
                active={minimized && open}
                onPress={() => (open ? onShowChat() : onOpen(entry.sessionId))}
              />
            )
          }
          return (
            <DockButton
              key={entry.key}
              id={`agent-${entry.key}`}
              label={entry.label}
              symbol={entry.symbol}
              selectedSymbol={entry.selectedSymbol}
              selected={minimized && open}
              onPress={() => (open ? onShowChat() : onOpen(entry.sessionId))}
            />
          )
        }
        const boardView = entry.view
        if (barSkin) {
          return (
            <ShellTabButton
              skin={barSkin}
              key={boardView}
              label={entry.label}
              symbol={entry.symbol as SFSymbolName}
              badge={boardView === 'code' ? codeCount : undefined}
              active={!minimized && boardView === view}
              onPress={() => onSelectView(boardView)}
            />
          )
        }
        return (
          <DockButton
            key={boardView}
            id={boardView}
            label={entry.label}
            symbol={entry.symbol}
            selectedSymbol={entry.selectedSymbol}
            count={boardView === 'code' ? codeCount : undefined}
            selected={!minimized && boardView === view}
            onPress={() => onSelectView(boardView)}
          />
        )
      })
  if (buttons.length <= DOCK_PAGE) {
    return (
      <div ref={onDockLayout ? dockLayoutRef : undefined} {...(barSkin ? shellTabRow[barSkin] : viewBar)} data-testid="next-board-views" role="tablist" style={barSkin ? undefined : style}>
        {barSkin ? <ShellTabWell skin={barSkin} /> : null}
        {buttons}
      </div>
    )
  }
  const pages: ReactNode[][] = []
  for (let i = 0; i < buttons.length; i += DOCK_PAGE) pages.push(buttons.slice(i, i + DOCK_PAGE))
  // a retro page keeps the bar's even slots, as the period's tab bar did
  const last = pages[pages.length - 1]!
  if (barSkin) for (let i = last.length; i < DOCK_PAGE; i++) last.push(<div key={`slot-${i}`} style={RETRO_EMPTY_SLOT} />)
  return (
    <div ref={setHost} {...dockHost} style={barSkin ? { height: TAB_ROW_HEIGHT[barSkin] } : style}>
      <UI.Scroll ref={scroll} axis="x" paging showsHorizontalScrollIndicator={false} style={barSkin ? { height: TAB_ROW_HEIGHT[barSkin] } : DOCK_SCROLL} data-testid="next-board-views">
        {width
          ? pages.map((page, index) => (
              <div key={index} ref={onDockLayout && index === chosenPage ? dockLayoutRef : undefined} {...(barSkin ? shellTabRow[barSkin] : viewBar)} role="tablist" style={{ width }}>
                {barSkin ? <ShellTabWell skin={barSkin} /> : null}
                {page}
              </div>
            ))
          : null}
      </UI.Scroll>
    </div>
  )
})

function DockButton({
  id,
  label,
  symbol,
  selectedSymbol,
  count,
  selected,
  onPress,
}: {
  id: string
  label: string
  symbol: string
  selectedSymbol?: string
  count?: number
  selected: boolean
  onPress: () => void
}) {
  return (
    <div
      {...(selected ? viewButtonSelected : viewButton)}
      data-testid={`next-board-view-${id}`}
      role="tab"
      aria-label={count ? `${label}, ${count}` : label}
      aria-selected={selected}
      onClick={onPress}
    >
      {/* only swap to a fill glyph when the symbol actually has one: swiftui
          renders nothing for symbolVariant(.fill) on symbols without a fill
          variant (gauge.with.dots.needle.67percent, code chevrons, etc.). */}
      <Swift.Image
        systemName={(selected && selectedSymbol ? selectedSymbol : symbol) as SFSymbolName}
        style={VIEW_SYMBOL}
        swiftStyle={{
          imageScale: 'medium',
          fontSize: 19,
          foregroundStyle: selected ? systemColor.label : systemColor.secondaryLabel,
          frameWithWidthAndHeightAndAlignment: { width: 28, height: 28, alignment: 'center' },
        }}
      />
      {count ? (
        <span {...viewCount} data-testid={`next-board-view-${id}-count`}>
          {count > 99 ? '99+' : count}
        </span>
      ) : null}
    </div>
  )
}

type BoardSessionsLanesSnapshot = {
  rows: readonly SessionRow[]
  tasks: ReturnType<typeof useStaffedLanes>['tasks']
  lanes: ReturnType<typeof useStaffedLanes>['lanes']
}
const EMPTY_BOARD_SESSIONS_LANES: BoardSessionsLanesSnapshot = {
  rows: [],
  tasks: [],
  lanes: [],
}

const BoardSessionsLanesBridge = memo(function BoardSessionsLanesBridge({
  onSnapshot,
}: {
  onSnapshot: (snapshot: BoardSessionsLanesSnapshot) => void
}) {
  const { rows } = useTeamMachineSessions()
  const { tasks, lanes } = useStaffedLanes(rows)
  useLayoutEffect(() => {
    onSnapshot({ rows, tasks, lanes })
  }, [lanes, onSnapshot, rows, tasks])
  return null
})

// the open chat's family: its topmost ancestor among the cards and everything
// under it, in the board's order.
function familyCards(cards: OverviewCard[], openId: string): OverviewCard[] {
  const byId = new Map(cards.map((card) => [card.sessionId, card]))
  let root = openId
  for (let parent = byId.get(root)?.session.parent_id; parent && byId.has(parent); parent = byId.get(parent)?.session.parent_id) root = parent
  const family = new Set([root])
  let grew = true
  while (grew) {
    grew = false
    for (const card of cards) {
      const parent = card.session.parent_id
      if (parent && family.has(parent) && !family.has(card.sessionId)) {
        family.add(card.sessionId)
        grew = true
      }
    }
  }
  return cards.filter((card) => family.has(card.sessionId))
}

const BoardSessions = memo(function BoardSessions({
  active,
  cards,
  centerRequest,
  openId,
  onOpen,
  emptyProjects,
  launchableWorkspaceKeys,
  onNewChatInWorkspace,
}: {
  active: boolean
  cards: OverviewCard[]
  centerRequest?: { sessionId: string; token: number }
  openId?: string
  onOpen: (id: string) => void
  emptyProjects?: readonly OverviewEmptyProject[]
  launchableWorkspaceKeys?: ReadonlySet<string>
  onNewChatInWorkspace?: (workspaceGroupKey: string) => void
}) {
  const [lanesSnapshot, setLanesSnapshot] = useState<BoardSessionsLanesSnapshot>(EMPTY_BOARD_SESSIONS_LANES)
  const onLanesSnapshot = useCallback((next: BoardSessionsLanesSnapshot) => {
    setLanesSnapshot((prev) =>
      prev.rows === next.rows && prev.tasks === next.tasks && prev.lanes === next.lanes ? prev : next,
    )
  }, [])
  const { rows: sessionRows, tasks: slotTasks, lanes: slotLanes } = lanesSnapshot
  const attention = useNeedsAttention(cards, openId, false)
  const [slotsEditor, setSlotsEditor] = useState<{ laneId: string; seatNumber?: number; open: boolean; visit: number }>()
  const slotLane = slotsEditor && slotTasks.find((task) => task.id === slotsEditor.laneId)
  const openSlotsEditor = useCallback((laneId: string, seatNumber?: number) => {
    setSlotsEditor((previous) => ({ laneId, seatNumber, open: true, visit: (previous?.visit ?? 0) + 1 }))
  }, [])
  const closeSlotsEditor = useCallback(() => {
    setSlotsEditor((current) => current && { ...current, open: false })
  }, [])
  return (
    <>
      {active || slotsEditor?.open ? <BoardSessionsLanesBridge onSnapshot={onLanesSnapshot} /> : null}
      <OverviewGrid
        groundColor="transparent"
        cards={cards}
        selectedSessionId={openId}
        centerSessionRequest={centerRequest}
        chatTargetSessionId={openId}
        onSelectSession={onOpen}
        onOpenSession={onOpen}
        hideFilterRow
        topInset={0}
        bottomInset={24}
        emptyProjects={emptyProjects}
        launchableWorkspaceKeys={launchableWorkspaceKeys}
        onNewChatInWorkspace={onNewChatInWorkspace}
        slotLanes={slotLanes}
        onConfigureSlots={openSlotsEditor}
        attention={attention.entries}
        getSessionMenuActions={attention.getMenuActions}
      />
      {slotLane && slotsEditor ? (
        <SlotsSheet
          key={slotsEditor.visit}
          lane={slotLane}
          tasks={slotTasks}
          sessions={sessionRows}
          seatNumber={slotsEditor.seatNumber}
          open={slotsEditor.open}
          onClose={closeSlotsEditor}
          onOpenTask={() => closeSlotsEditor()}
          onOpenSession={(id) => {
            closeSlotsEditor()
            onOpen(id)
          }}
        />
      ) : null}
    </>
  )
})

const page = style(column, fill, { backgroundColor: systemColor.systemBackground })
const coverPage = style(column, cover)
const splitPage = style(row, fill)
const boardView = style(column, fill)
const raisedStrip = style({ position: 'relative', zIndex: 1, paddingBottom: 4 })
const RAISED_CONTENT = { position: 'relative', zIndex: 1 } as const
// box-none: the full-width centering wrapper passes touches through to the feed.
const capsule = style(column, {
  position: 'absolute',
  left: 10,
  right: 10,
  alignItems: 'center',
  zIndex: 40,
  pointerEvents: 'none',
  userSelect: 'none',
})
const capsuleShell = style(column, {
  borderRadius: CAPSULE_RADIUS,
})
// above the board sheet, the pip deck and the placed composer.
const infoLayer = { ...overlayAbsoluteFill, zIndex: 100003 } as const
const sidebarFrame = style(column, {
  width: SIDEBAR_WIDTH,
  backgroundColor: systemColor.secondarySystemBackground,
  borderWidth: 0,
  borderRightWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderRightColor: systemColor.separator,
})
const viewButton = style(column, {
  position: 'relative',
  width: 56,
  height: VIEW_BAR_HEIGHT,
  borderRadius: 14,
  alignItems: 'center',
  justifyContent: 'center',
  userSelect: 'none',
  opacity: { default: 1, active: 0.5 },
  // the slop meets the neighbor's across the bar's gap and reaches past
  // the bar's top and bottom, so a near miss still lands.
  '--one-hit-slop-top': 10,
  '--one-hit-slop-bottom': 8,
  '--one-hit-slop-left': 5,
  '--one-hit-slop-right': 5,
})
const viewButtonSelected = style(viewButton, { backgroundColor: systemColor.tertiarySystemFill })
const SHEET_BAR = { marginTop: SHEET_BAR_TOP, marginBottom: SHEET_BAR_BOTTOM }
const DOCK_PAGE = 5
const dockHost = style(column, { height: VIEW_BAR_HEIGHT, alignSelf: 'stretch' })
const DOCK_SCROLL = { height: VIEW_BAR_HEIGHT }
const RETRO_EMPTY_SLOT = { flex: 1 }
const viewBar = style(row, { height: VIEW_BAR_HEIGHT, alignItems: 'center', justifyContent: 'center', gap: 10, userSelect: 'none' })
const VIEW_SYMBOL = { width: 28, height: 28 }
const viewCount = style(textSize[1], { position: 'absolute', top: 4, right: 6, fontVariant: 'tabular-nums', fontWeight: '600', color: 'var(--color10)' })
const nextChatPeekCard = style(column, {
  position: 'absolute',
  top: 0,
  right: 0,
  bottom: 0,
  left: 0,
  zIndex: 50,
  pointerEvents: 'none',
  justifyContent: 'center',
  alignItems: 'flex-start',
  paddingLeft: 24,
  paddingRight: 24,
  gap: 8,
  borderWidth: 0,
  borderLeftWidth: 'var(--hairline)',
  borderStyle: 'solid',
  borderLeftColor: systemColor.separator,
  boxShadow: '-10px 0 28px rgba(0, 0, 0, 0.14)',
})
const nextChatPeekBadge = style(row, {
  alignItems: 'center',
  paddingLeft: 10,
  paddingRight: 10,
  paddingTop: 4,
  paddingBottom: 4,
  borderRadius: 999,
  backgroundColor: systemColor.tertiarySystemFill,
})
const nextChatPeekEyebrow = style(textSize[1], {
  fontWeight: '600',
  color: systemColor.secondaryLabel,
})
const nextChatPeekTitle = style(textSize[6], {
  fontWeight: '700',
  color: systemColor.label,
})
const nextChatPeekSubtitle = style(textSize[2], {
  color: systemColor.secondaryLabel,
})
const nextChatPeekSummary = style(textSize[3], {
  color: systemColor.secondaryLabel,
  maxWidth: 300,
})
const endOfListPill = style(row, {
  position: 'absolute',
  right: 12,
  zIndex: 50,
  pointerEvents: 'none',
  paddingLeft: 10,
  paddingRight: 10,
  paddingTop: 6,
  paddingBottom: 6,
  borderRadius: 999,
  backgroundColor: systemColor.tertiarySystemFill,
})

